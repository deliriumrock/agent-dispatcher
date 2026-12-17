//! What is done with a letter, and when.
//!
//! The postman does not follow events. At every look it compares the mailboxes with their
//! delivery logs and takes the next step of every letter that is not done yet. So it does
//! not matter which events it has seen, how often it looks, or whether it was running when
//! the letter came.
//!
//! The steps of a letter: it is posted to the pull request; a review is copied to
//! `_docs/___result_review.md`; then a review wakes the author, to answer it or to merge, and
//! everything else goes to the owner. Each step is in the log before the next one is taken.
//!
//! What is only true for a while is asked anew before it is used. GitHub is asked before anything
//! is posted or typed, and takes its time, so everything on this machine comes after it: right
//! before each step the mailboxes, the addresses and the sessions are looked up as if for the first
//! time, and who the author is is settled then ([`Carrier::go_on`]). What has been true once is in
//! the log, and no time of a file stands against it.
//!
//! Where a letter belongs is not guessed. GitHub tells which pull request it is about, and when
//! the repository has not one address but several, or the pull request is reached by two, the
//! letter waits and the owner hears of it. So it does when a later letter lies where nobody knows
//! which pull request it is about, or when the log has the letter on another pull request.

use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use disp::agents;
use disp::board::{self, Board, Row};
use disp::config::{self, Paths};
use disp::handover;
use disp::model::{Session, Status, View};
use disp::running;
use disp::store::{self, JournalEvent};
use disp::tr;

use crate::config::Config;
use crate::ledger::{DROPPED, Entry, Key, Ledger, NOT_CHOSEN, Progress, Step};
use crate::letter::{self, Found, Kind, Letter, Name, Verdict};
use crate::outside::{Outside, Pull, Said};
use crate::project::{self, Mailboxes, Places, Project, Standing};
use crate::repository::Place;
use crate::state::{State, Waiting};

/// How long a file must have been left alone before it is read as a letter.
const SETTLED: Duration = Duration::from_secs(5);

/// How soon a letter that waits for an agent is tried again: at first, and once it has waited
/// for long. Each attempt asks GitHub, and a pane may stay in focus for a night.
const AGAIN: (i64, i64) = (5, 30);

/// How soon a letter is tried again when GitHub did not answer.
const GITHUB_AGAIN: Duration = Duration::from_secs(60);

/// How long GitHub may be silent before the owner is told.
const GITHUB_SILENT: i64 = 600;

/// How long what GitHub told of a pull request is good for. Right before something that cannot
/// be taken back GitHub is asked anew.
const PULL_FRESH: Duration = Duration::from_secs(60);

/// Why a letter waits. Each of these passes by itself or by what the owner does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Wait {
    /// Its writer has not finished the turn it was written in.
    Writing,
    /// The postman is paused.
    Paused,
    /// GitHub did not answer.
    GitHub,
    /// The delivery log cannot be read or written.
    Log(String),
    /// Git does not tell which repository the letter is in.
    Repository(String),
    /// The repository of the letter does not have one address, but these.
    Addresses(Vec<String>),
    /// Its mailbox, or what its address leads to, has changed since it was read.
    Changed,
    /// This later letter may be about the same pull request, and nobody knows.
    Newer(PathBuf),
    /// The log has it on another pull request.
    Elsewhere,
    /// There are files with its name that hold different things.
    Versions(String),
    /// The author's pane is in focus.
    Focused(String),
    /// The author is at work, or waits for the owner.
    Busy(String),
    /// The author's pane shows something else, or may do so.
    Covered(String),
    /// The author's session has failed or hangs.
    Failed(String),
    /// Nobody knows which of these sessions the letter is for.
    Several(String),
    /// Programs of disp run that may change a session unseen.
    Old(String),
    /// The owner could not be notified.
    Unheard,
}

impl Wait {
    /// The word for the queue.
    fn key(&self) -> &'static str {
        match self {
            Wait::Writing => "writing",
            Wait::Paused => "paused",
            Wait::GitHub => "github",
            Wait::Log(_) => "log",
            Wait::Repository(_) => "repository",
            Wait::Addresses(_) => "addresses",
            Wait::Changed => "changed",
            Wait::Newer(_) => "newer",
            Wait::Elsewhere => "elsewhere",
            Wait::Versions(_) => "versions",
            Wait::Focused(_) => "focus",
            Wait::Busy(_) => "busy",
            Wait::Covered(_) => "covered",
            Wait::Failed(_) => "failed",
            Wait::Several(_) => "several",
            Wait::Old(_) => "old",
            Wait::Unheard => "owner",
        }
    }

    /// The reason for a person.
    fn why(&self) -> String {
        match self {
            Wait::Writing => tr!(
                "its writer has not finished the turn",
                "его автор ещё не закончил ход",
                "його автор ще не закінчив хід"
            ),
            Wait::Paused => tr!(
                "the postman is paused",
                "почтальон на паузе",
                "листоноша на паузі"
            ),
            Wait::GitHub => tr!(
                "GitHub does not answer",
                "GitHub не отвечает",
                "GitHub не відповідає"
            ),
            Wait::Log(err) => tr!(
                "the delivery log cannot be used: {err}",
                "журнал доставки недоступен: {err}",
                "журнал доставки недоступний: {err}"
            ),
            Wait::Repository(top) => tr!(
                "git does not tell which repository {top} is",
                "git не говорит, что за репозиторий в {top}",
                "git не каже, що за репозиторій у {top}"
            ),
            Wait::Addresses(all) if all.is_empty() => tr!(
                "its repository has no address on GitHub: pass it on yourself, then postman drop <letter>",
                "у его репозитория нет адреса на GitHub: передай письмо сам, потом postman drop <письмо>",
                "у його репозиторію немає адреси на GitHub: передай лист сам, потім postman drop <лист>"
            ),
            Wait::Addresses(all) => tr!(
                "its repository has more than one address: {}; leave one of them in git remote, or pass it on yourself, then postman drop <letter>",
                "у его репозитория не один адрес: {}; оставь в git remote один из них или передай письмо сам, потом postman drop <письмо>",
                "у його репозиторію не одна адреса: {}; залиш у git remote одну з них або передай лист сам, потім postman drop <лист>",
                all.join(", ")
            ),
            Wait::Changed => tr!(
                "the letters, or where their repository leads, have just changed",
                "письма или адрес их репозитория только что изменились",
                "листи або адреса їхнього репозиторію щойно змінилися"
            ),
            Wait::Newer(letter) => tr!(
                "nobody knows whether {} is a later letter of the same pull request: put that one right, or choose with postman send <letter> or postman drop <letter>",
                "неизвестно, не из этого ли PR более позднее письмо {}: разберись с ним или выбери: postman send <письмо> или postman drop <письмо>",
                "невідомо, чи не з цього PR пізніший лист {}: розберися з ним або вибери: postman send <лист> чи postman drop <лист>",
                letter.display()
            ),
            Wait::Elsewhere => tr!(
                "it, or one that is the same, went to another pull request; if it belongs to this one, postman send <letter>, else postman drop <letter>",
                "оно или такое же письмо ушло в другой PR; если его место в этом — postman send <письмо>, иначе postman drop <письмо>",
                "він або такий самий лист пішов до іншого PR; якщо його місце в цьому — postman send <лист>, інакше postman drop <лист>"
            ),
            Wait::Versions(files) => tr!(
                "there are different versions of it: {files}; choose with postman send <letter>",
                "есть разные версии этого письма: {files}; выбери: postman send <письмо>",
                "є різні версії цього листа: {files}; вибери: postman send <лист>"
            ),
            Wait::Focused(place) => tr!(
                "the author's pane {place} is in focus",
                "панель автора {place} в фокусе",
                "панель автора {place} у фокусі"
            ),
            Wait::Busy(why) => tr!(
                "the author is busy: {why}",
                "автор занят: {why}",
                "автор зайнятий: {why}"
            ),
            Wait::Covered(place) => tr!(
                "the author's pane {place} shows another session, or the author is not in front there",
                "в панели автора {place} видна другая сессия, или автор там не на переднем плане",
                "у панелі автора {place} видно іншу сесію, або автор там не на передньому плані"
            ),
            Wait::Unheard => tr!(
                "you could not be notified: check the notification settings of disp",
                "не удалось послать тебе уведомление: проверь настройки уведомлений disp",
                "не вдалося надіслати тобі сповіщення: перевір налаштування сповіщень disp"
            ),
            Wait::Failed(why) => tr!(
                "the author's session needs you: {why}",
                "сессии автора нужен ты: {why}",
                "сесії автора потрібен ти: {why}"
            ),
            Wait::Several(sessions) => tr!(
                "it is not clear which session is the author's: {sessions}; choose with postman send <letter> <session>",
                "неясно, какая сессия — автор: {sessions}; выбери: postman send <письмо> <сессия>",
                "неясно, яка сесія — автор: {sessions}; вибери: postman send <лист> <сесія>"
            ),
            Wait::Old(programs) => tr!(
                "restart the old programs of disp first: {programs}",
                "сначала перезапусти старые программы disp: {programs}",
                "спершу перезапусти старі програми disp: {programs}"
            ),
        }
    }

    /// What the owner is told about, once for a letter. `None`: nothing to tell yet.
    fn told_as(&self, since: i64, now: i64) -> Option<&'static str> {
        match self {
            Wait::Writing | Wait::Paused | Wait::Changed | Wait::Unheard => None,
            Wait::GitHub | Wait::Log(_) => (now - since >= GITHUB_SILENT).then_some("silent"),
            Wait::Repository(_) => (now - since >= GITHUB_SILENT).then_some("repository"),
            Wait::Newer(_) => (now - since >= GITHUB_SILENT).then_some("newer"),
            Wait::Elsewhere => Some("elsewhere"),
            Wait::Addresses(_) => Some("addresses"),
            Wait::Versions(_) => Some("versions"),
            Wait::Focused(_) | Wait::Busy(_) => Some("waits"),
            Wait::Covered(_) => Some("covered"),
            Wait::Failed(_) => Some("failed"),
            Wait::Several(_) => Some("several"),
            // Told once for all letters.
            Wait::Old(_) => None,
        }
    }

    /// How soon to try again a letter that has waited for `waited` seconds.
    fn again(&self, waited: i64) -> Duration {
        match self {
            Wait::GitHub | Wait::Log(_) | Wait::Unheard => GITHUB_AGAIN,
            _ => {
                let seconds = (waited / 4).clamp(AGAIN.0, AGAIN.1);
                Duration::from_secs(seconds.unsigned_abs())
            }
        }
    }
}

/// What a letter is judged by besides itself. While it stays the same the next step may be taken.
#[derive(Debug, PartialEq, Eq)]
struct Around {
    /// What is known of its repository.
    standing: Standing,
    /// The letters of its pull request.
    letters: BTreeSet<File>,
    /// The addresses its pull request is reached by in the mailboxes, if there are several.
    addresses: Vec<String>,
    /// The letters with the same number that may be of the same repository, when nobody knows
    /// which pull request they are about.
    unknown: BTreeMap<File, Name>,
}

/// A letter and all that is known about it while its steps are taken.
struct Case<'a> {
    project: &'a Project,
    /// What GitHub knows its pull request by; empty while that is not known.
    pull: String,
    around: Around,
    /// The files with letters of the number, in whatever mailbox, as they were last read.
    read: BTreeSet<File>,
    /// All letters of the project.
    letters: &'a [Found],
    /// The sessions of disp.
    rows: Rc<Vec<Row>>,
    found: &'a Found,
    progress: Progress,
    /// The owner waits for the outcome at a terminal (`postman send`): nobody is notified,
    /// and the pause does not hold the letter back.
    by_hand: bool,
    /// What the owner was last told about the letter.
    told: String,
}

impl Case<'_> {
    /// `found`, a letter of the same pull request, as it is looked up in the log.
    fn key<'b>(&'b self, found: &'b Found) -> Key<'b> {
        Key {
            found,
            project: self.project.standing.id().unwrap_or_default(),
            pull: &self.pull,
        }
    }

    /// The files with this very letter.
    fn copies(&self) -> impl Iterator<Item = &Found> {
        let found = self.found;
        self.letters
            .iter()
            .filter(|copy| copy.sha256 == found.sha256 && copy.name.pr == found.name.pr)
    }

    /// Why nobody knows which pull request the letter is about. `None` when it is known.
    fn unknown_pull(&self) -> Option<Wait> {
        match &self.project.standing {
            Standing::Untold => {
                let top = self.project.top.to_string_lossy().into_owned();
                Some(Wait::Repository(top))
            }
            Standing::Several(all) => Some(Wait::Addresses(all.clone())),
            Standing::Nowhere(_) => Some(Wait::Addresses(Vec::new())),
            Standing::At(_) => self.pull.is_empty().then_some(Wait::GitHub),
        }
    }
}

/// A pull request: the address of its repository, and its number.
type Number = (String, u64);

/// A file, and the digest of what was in it.
type File = (PathBuf, String);

/// Carries letters.
pub struct Carrier {
    config: Config,
    state: State,
    outside: Outside,
    ledger: Ledger,
    /// What GitHub told of a pull request, and when.
    pulls: HashMap<Number, (Instant, Pull)>,
    /// What GitHub knows the pull requests by, as it has told this postman.
    ids: HashMap<Number, String>,
    /// When GitHub was last asked what it knows a pull request by, and did not answer.
    silent: HashMap<Number, Instant>,
    /// When a letter is to be tried again.
    retry: HashMap<File, Instant>,
    /// The files with which nothing is left to be done, and how many lines the log had about
    /// each then.
    done: HashMap<File, usize>,
    places: Rc<Places>,
    /// The event journal of disp, read once for a look.
    journal: OnceCell<Vec<JournalEvent>>,
}

impl Carrier {
    /// A postman with the given settings and state.
    pub fn new(config: Config, state: State, outside: Outside) -> Result<Carrier, String> {
        let ledger = state.ledger().map_err(|err| err.to_string())?;
        Ok(Carrier {
            config,
            state,
            outside,
            ledger,
            pulls: HashMap::new(),
            ids: HashMap::new(),
            silent: HashMap::new(),
            retry: HashMap::new(),
            done: HashMap::new(),
            places: Rc::default(),
            journal: OnceCell::new(),
        })
    }

    /// Looks through the mailboxes of all known projects once, takes what steps can be
    /// taken, and keeps what waits in the queue.
    pub fn look(&mut self) -> Result<(), String> {
        let _turn = self.state.turn()?;
        self.ledger = self.state.ledger().map_err(|err| err.to_string())?;
        let since = self
            .state
            .since(config::now())
            .map_err(|err| err.to_string())?;
        let boxes = project::mailboxes(&Board::load().rows(), &self.config);
        let letters = self.letters(&boxes);
        // While no letter has anything left to be done, git need not be asked about them.
        if !letters.iter().any(|found| self.may_be_due(found, since)) {
            return self.state.set_queue(&[]).map_err(|err| err.to_string());
        }
        self.places.forget();
        let projects = self.projects(boxes, letters);
        // Which pull request each letter is about comes first: without that the log does not
        // tell what has been done with it.
        for (project, letters) in &projects {
            for found in letters {
                if !self.state.paused() && self.may_be_due(found, since) {
                    self.identify(project, found.name.pr);
                }
            }
        }
        // The sessions are looked at after the letters, all of them: GitHub may keep a letter
        // for a while, and a record read before the next one was written does not tell that
        // its writer is at work.
        let rows = Rc::new(Board::load().rows());
        self.journal = OnceCell::new();
        let earlier = self.state.queue();
        let projects = self.in_order(projects);
        let mut queue: Vec<Waiting> = Vec::new();
        let mut elsewhere = HashSet::new();
        for (project, letters) in &projects {
            // A letter copied to another folder or clone is the same letter.
            let mut seen = HashSet::new();
            for found in letters {
                if self.is_done(found) || !seen.insert((found.name.pr, found.sha256.clone())) {
                    continue;
                }
                // A repository without an address has no pull requests of its own, so what lies
                // there is a copy.
                if matches!(project.standing, Standing::Nowhere(_))
                    && elsewhere.contains(&found.sha256)
                {
                    if !queue.iter().any(|item| item.sha256 == found.sha256) {
                        self.set_done(found);
                    }
                    continue;
                }
                let mut case = Case {
                    project,
                    pull: self.pull_id(project, found.name.pr),
                    around: self.around(&projects, project, found.name.pr),
                    read: BTreeSet::new(),
                    letters,
                    rows: Rc::clone(&rows),
                    found,
                    progress: Progress::default(),
                    by_hand: false,
                    told: String::new(),
                };
                let before = earlier.iter().find(|item| {
                    item.sha256 == found.sha256
                        && case.copies().any(|copy| copy.path == item.letter)
                });
                queue.extend(self.look_at(&mut case, since, before));
            }
            if matches!(project.standing, Standing::At(_)) {
                elsewhere.extend(letters.iter().map(|found| found.sha256.clone()));
            }
        }
        self.state.set_queue(&queue).map_err(|err| err.to_string())
    }

    /// The letters in all mailboxes but those the settings skip by name, and the logs that lie
    /// with them.
    fn letters(&mut self, boxes: &Mailboxes) -> Vec<Found> {
        let tops = boxes
            .iter()
            .filter(|(_, main)| !project::is_skipped(main, &self.config))
            .map(|(place, _)| place);
        let letters = letter::mailbox(tops);
        for found in &letters {
            // A log that cannot be read is told of when the letter has its turn.
            let _ = self.ledger.include(folder(found));
        }
        letters
    }

    /// The projects the mailboxes belong to, each with its letters.
    fn projects(&self, boxes: Mailboxes, mut letters: Vec<Found>) -> Vec<(Project, Vec<Found>)> {
        project::known(boxes, &self.config, &self.places)
            .into_iter()
            .map(|project| {
                let own = project.take_letters(&mut letters);
                (project, own)
            })
            .collect()
    }

    /// The projects with their letters in the order they came, each as old as the log knows it to
    /// be: the file it was first in may be gone, and a copy be all that is left.
    fn in_order(&self, mut projects: Vec<(Project, Vec<Found>)>) -> Vec<(Project, Vec<Found>)> {
        for (project, letters) in &mut projects {
            for found in letters.iter_mut() {
                let known = self.ledger.written(Key {
                    found,
                    project: project.standing.id().unwrap_or_default(),
                    pull: &self.pull_id(project, found.name.pr),
                });
                if let Some(at) = known.filter(|at| *at < unix(found.written)) {
                    found.written = moment(at);
                }
            }
            letter::sort(letters);
        }
        projects
    }

    /// What the letters of the pull request `number` of `project`, one of `projects`, are judged by.
    fn around(&self, projects: &[(Project, Vec<Found>)], project: &Project, number: u64) -> Around {
        let is_own = |other: &Project| other.boxes == project.boxes;
        let letters: BTreeSet<File> = projects
            .iter()
            .filter(|(other, _)| is_own(other))
            .flat_map(|(_, letters)| letters)
            .filter(|found| found.name.pr == number)
            .map(file)
            .collect();
        let known = self.known_pulls();
        let pull_of = |other: &Project| match &other.standing {
            Standing::At(address) => known.get(&(address.clone(), number)),
            _ => None,
        };
        let since = self.state.started().ok().flatten();
        let is_ours = |found: &Found| since.is_some_and(|since| found.written >= since);
        let unknown = projects
            .iter()
            .filter(|(other, _)| !is_own(other) && pull_of(other).is_none())
            .filter_map(|(other, theirs)| {
                let theirs: Vec<(File, Name)> = theirs
                    .iter()
                    .filter(|found| found.name.pr == number)
                    // What was carried by hand before the first start says nothing.
                    .filter(|found| is_ours(found) || self.ledger.lines(&found.sha256) > 0)
                    // A copy is no other letter.
                    .filter(|found| !letters.iter().any(|(_, sha256)| *sha256 == found.sha256))
                    .map(|found| (file(found), found.name))
                    .collect();
                // Git is asked about the history only when there is a letter it matters for.
                (!theirs.is_empty() && project.may_be(other)).then_some(theirs)
            })
            .flatten()
            .collect();
        let pull = self.pull_id(project, number);
        let addresses = self.addresses(projects).remove(&pull).unwrap_or_default();
        Around {
            standing: project.standing.clone(),
            letters,
            addresses,
            unknown,
        }
    }

    /// The same as it is now, as if the postman had just begun to look. `None` when the mailbox of
    /// the letter is not there any more, or another one has come meanwhile.
    fn around_now(&mut self, case: &mut Case) -> Option<Around> {
        let number = case.found.name.pr;
        self.places.forget();
        let boxes = self.boxes_with(number).0;
        let projects = self.projects(boxes.clone(), Vec::new());
        // Git takes its time too, so the letters are read after it.
        let (now, mut letters) = self.boxes_with(number);
        if now != boxes {
            return None;
        }
        case.read = letters.iter().map(file).collect();
        let projects = projects
            .into_iter()
            .map(|(project, _)| {
                let own = project.take_letters(&mut letters);
                (project, own)
            })
            .collect();
        let projects = self.in_order(projects);
        let (project, _) = projects
            .iter()
            .find(|(project, _)| project.boxes.contains(&case.found.top))?;
        Some(self.around(&projects, project, number))
    }

    /// The mailboxes with letters of pull requests with this number, and those letters.
    fn boxes_with(&mut self, number: u64) -> (Mailboxes, Vec<Found>) {
        let mut boxes = project::mailboxes(&Board::load().rows(), &self.config);
        let mut letters = self.letters(&boxes);
        letters.retain(|found| found.name.pr == number);
        // One the settings skip by name has no letters here, and takes its other clones along.
        boxes.retain(|place, main| {
            project::is_skipped(main, &self.config)
                || letters.iter().any(|found| found.top == *place)
        });
        (boxes, letters)
    }

    /// What GitHub knows the pull request `number` of the project by; empty when that is not
    /// known.
    fn pull_id(&self, project: &Project, number: u64) -> String {
        let Standing::At(address) = &project.standing else {
            return String::new();
        };
        let id = self.ids.get(&(address.clone(), number));
        id.cloned().unwrap_or_default()
    }

    /// Asks GitHub what it knows the pull request `number` of the project by, unless it has told,
    /// or been silent just now.
    fn identify(&mut self, project: &Project, number: u64) {
        let Standing::At(address) = &project.standing else {
            return;
        };
        let key = (address.clone(), number);
        let just_asked = |at: &Instant| at.elapsed() < GITHUB_AGAIN;
        if self.ids.contains_key(&key) || self.silent.get(&key).is_some_and(just_asked) {
            return;
        }
        match self.outside.pull(&project.top, number) {
            Some(pull) => {
                self.silent.remove(&key);
                self.ids.insert(key, pull.id);
            }
            None => {
                self.silent.insert(key, Instant::now());
            }
        }
    }

    /// What GitHub knows the pull requests by, as it has told once. It was not asked about a mailbox
    /// in which everything is done: there the log tells.
    fn known_pulls(&self) -> HashMap<Number, String> {
        let mut known = self.ledger.pulls();
        known.extend(self.ids.clone());
        known
    }

    /// The addresses of the pull requests that are reached by more than one in the mailboxes: an
    /// alias of `ssh`, or a name the repository had once. Each of those mailboxes has only a part
    /// of the letters, so none of them tells who the author is or what came last.
    fn addresses(&self, projects: &[(Project, Vec<Found>)]) -> HashMap<String, Vec<String>> {
        let known = self.known_pulls();
        let mut found: HashMap<String, BTreeSet<String>> = HashMap::new();
        for (project, letters) in projects {
            let Standing::At(address) = &project.standing else {
                continue;
            };
            for letter in letters {
                if let Some(pull) = known.get(&(address.clone(), letter.name.pr)) {
                    let addresses = found.entry(pull.clone()).or_default();
                    addresses.insert(address.clone());
                }
            }
        }
        found
            .into_iter()
            .filter(|(_, addresses)| addresses.len() > 1)
            .map(|(pull, addresses)| (pull, addresses.into_iter().collect()))
            .collect()
    }

    /// Whether something may be left to be done with the file, before its pull request is known.
    /// One that was written before the first start is left alone, unless the log knows its text.
    fn may_be_due(&self, found: &Found, since: SystemTime) -> bool {
        let key = Key {
            found,
            project: "",
            pull: "",
        };
        let progress = self.ledger.progress(key);
        is_settled(found)
            && !self.is_done(found)
            && (progress.closed.is_none() || progress.moved)
            && (found.written >= since || self.ledger.lines(&found.sha256) > 0)
    }

    /// Whether it is known that nothing is left to be done with the file.
    fn is_done(&self, found: &Found) -> bool {
        self.done.get(&file(found)) == Some(&self.ledger.lines(&found.sha256))
    }

    /// Notes that nothing is left to be done with the file, until the log tells something new.
    fn set_done(&mut self, found: &Found) {
        let lines = self.ledger.lines(&found.sha256);
        self.done.insert(file(found), lines);
    }

    /// Notes of all files with the letter that nothing is left to be done.
    fn all_done(&mut self, case: &Case) {
        // Once its pull request is known it may turn out to be another letter than the one whose
        // file is gone.
        if case.progress.moved && case.pull.is_empty() {
            return;
        }
        for copy in case.copies() {
            // A copy stays one when the address of its working copy changes: the log has its file
            // too.
            if let Some(how) = case.progress.closed.as_ref()
                && !self.ledger.knows_file(copy)
                && self.note(case, copy, Step::Closed, how).is_err()
            {
                continue;
            }
            self.set_done(copy);
        }
    }

    /// Whether it is time to do something with the letter. One from before the first start is
    /// left alone, unless the owner has sent it.
    fn is_due(&self, case: &Case, since: SystemTime) -> bool {
        case.progress.closed.is_none()
            && (case.progress != Progress::default() || case.found.written >= since)
            && is_settled(case.found)
    }

    /// Takes the next steps of one letter, if it is its time. Returns the letter if it
    /// waits; `before` is how it waited at the last look.
    fn look_at(
        &mut self,
        case: &mut Case,
        since: SystemTime,
        before: Option<&Waiting>,
    ) -> Option<Waiting> {
        let now = config::now();
        let first = before.map_or(now, |item| item.since);
        let read = self.look_up(case);
        if !self.is_due(case, since) {
            if is_settled(case.found) {
                self.all_done(case);
            }
            return None;
        }
        // Without all of the log nobody knows what has been done.
        if let Err(err) = read {
            return Some(waiting(case, &Wait::Log(err.to_string()), first));
        }
        let paused = self.state.paused();
        let file = file(case.found);
        match (self.retry.get(&file), before) {
            (Some(at), Some(item)) if !paused && Instant::now() < *at => return Some(item.clone()),
            _ => {}
        }
        // GitHub may have taken its time with the letters before this one.
        self.places.forget();
        let wait = if paused {
            Wait::Paused
        } else {
            let taken = match self.recover(case) {
                Ok(false) => match case.unknown_pull() {
                    Some(unknown) => Err((unknown, false)),
                    None if !self.turn_is_over(case) => Err((Wait::Writing, false)),
                    None => self.carry(case).map_err(|wait| (wait, true)),
                },
                Ok(true) => Ok(()),
                Err(wait) => Err((wait, true)),
            };
            match taken {
                Ok(()) => {
                    self.retry.remove(&file);
                    return None;
                }
                // What takes no time to find out is looked at every time.
                Err((wait, false)) => wait,
                Err((wait, true)) => {
                    let again = Instant::now() + wait.again(now - first);
                    self.retry.insert(file, again);
                    wait
                }
            }
        };
        if let Some(about) = wait.told_as(first, now) {
            let text = tr!("waits: {}", "ждёт: {}", "чекає: {}", wait.why());
            // Not logged, not told: the next look tells it.
            let told = self.tell_owner(case, about, &text);
            if told.is_ok() && matches!(wait, Wait::Versions(_)) {
                // One question about all versions of a letter.
                for other in self.open_versions(case) {
                    if !self.ledger.progress(case.key(other)).told.contains(about) {
                        let _ = self.note(case, other, Step::Told, about);
                    }
                }
            }
        }
        Some(waiting(case, &wait, first))
    }

    /// Delivers one letter as the owner asks, to the session the owner names, if any: also
    /// while paused, after the last round, and when it has ended without the author. Nothing
    /// is typed into a pane that is busy or in focus all the same; the letter then waits with
    /// the others. Returns why it was not delivered.
    pub fn send(&mut self, path: &Path, session: Option<&str>) -> Result<(), String> {
        self.with(path, |postman, case| {
            if case.progress.woken {
                return Err(tr!(
                    "this letter has been delivered already",
                    "это письмо уже доставлено",
                    "цей лист уже доставлено"
                ));
            }
            let session = match session {
                Some(wanted) => case
                    .rows
                    .iter()
                    .map(|row| (&row.sid, &row.session))
                    .find(|(sid, session)| *sid == wanted || session.session_id == wanted)
                    .filter(|(_, session)| !session.ended)
                    .map(|(_, session)| session.session_id.clone())
                    .ok_or_else(|| {
                        tr!(
                            "no open session {wanted}: see disp ls",
                            "нет открытой сессии {wanted}: смотри disp ls",
                            "немає відкритої сесії {wanted}: дивись disp ls"
                        )
                    })?,
                None => String::new(),
            };
            case.by_hand = true;
            postman
                .log(case, Step::Asked, &session)
                .and_then(|()| postman.recover(case))
                .and_then(|done| if done { Ok(()) } else { postman.carry(case) })
                .map_err(|wait| wait.why())?;
            if case.progress.woken {
                Ok(())
            } else {
                Err(case.told.clone())
            }
        })
    }

    /// Leaves one letter alone from now on.
    pub fn drop(&mut self, path: &Path) -> Result<(), String> {
        self.with(path, |postman, case| {
            // When GitHub does not tell which pull request it is about, the log tells the file.
            postman
                .log(case, Step::Closed, DROPPED)
                .map_err(|wait| wait.why())
        })
    }

    /// Runs `action` on the letter in the file `path`.
    fn with(
        &mut self,
        path: &Path,
        action: impl FnOnce(&mut Carrier, &mut Case<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        let _turn = self.state.turn()?;
        self.ledger = self.state.ledger().map_err(|err| err.to_string())?;
        self.places.forget();
        let boxes = project::mailboxes(&Board::load().rows(), &self.config);
        let letters = self.letters(&boxes);
        let projects = self.projects(boxes, letters);
        for (project, letters) in &projects {
            if let Some(found) = letters.iter().find(|found| found.path == path) {
                self.identify(project, found.name.pr);
            }
        }
        self.journal = OnceCell::new();
        let rows = Rc::new(Board::load().rows());
        let projects = self.in_order(projects);
        for (project, letters) in &projects {
            let Some(found) = letters.iter().find(|found| found.path == path) else {
                continue;
            };
            let mut case = Case {
                project,
                pull: self.pull_id(project, found.name.pr),
                around: self.around(&projects, project, found.name.pr),
                read: BTreeSet::new(),
                letters,
                rows: Rc::clone(&rows),
                found,
                progress: Progress::default(),
                by_hand: false,
                told: String::new(),
            };
            self.look_up(&mut case).map_err(|err| err.to_string())?;
            let done = action(self, &mut case);
            if case.progress.closed.is_some() {
                let mut queue = self.state.queue();
                queue.retain(|item| {
                    item.sha256 != found.sha256
                        || !case.copies().any(|copy| copy.path == item.letter)
                });
                self.state
                    .set_queue(&queue)
                    .map_err(|err| err.to_string())?;
            }
            return done;
        }
        Err(tr!(
            "{} is not a letter in _docs/tasks of a known project",
            "{} — не письмо в _docs/tasks известного проекта",
            "{} — не лист у _docs/tasks відомого проєкту",
            path.display()
        ))
    }

    /// Looks up what has been done with the letter, in the logs of all folders it lies in. An
    /// error when one of them cannot be read.
    fn look_up(&mut self, case: &mut Case) -> io::Result<()> {
        let mut read = Ok(());
        for copy in case.copies() {
            read = read.and(self.ledger.include(folder(copy)));
        }
        case.progress = self.ledger.progress(case.key(case.found));
        read
    }

    /// The files with the name of the letter that hold something else and are not done with.
    fn open_versions<'a>(&self, case: &Case<'a>) -> Vec<&'a Found> {
        let found = case.found;
        case.letters
            .iter()
            .filter(|other| other.file == found.file && other.sha256 != found.sha256)
            .filter(|other| self.ledger.progress(case.key(other)).closed.is_none())
            .collect()
    }

    /// Whether the letter is in order and the owner has not set it aside.
    fn counts(&self, case: &Case, found: &Found) -> bool {
        found.letter.is_ok() && !self.is_set_aside(case, found)
    }

    /// Whether the owner does not want the letter carried.
    fn is_set_aside(&self, case: &Case, found: &Found) -> bool {
        let closed = self.ledger.progress(case.key(found)).closed;
        matches!(closed.as_deref(), Some(DROPPED | NOT_CHOSEN))
    }

    /// Whether `other` has come after the letter. One of a later round or kind has, also when its
    /// header is not in order, or not there yet: it has a name, and what it says is not known.
    fn is_overtaken_by(&self, case: &Case, other: &Found) -> bool {
        let found = case.found;
        other.name.pr == found.name.pr
            && match other.name.order(&found.name) {
                Ordering::Greater => !self.is_set_aside(case, other),
                Ordering::Equal => other.written > found.written && self.counts(case, other),
                Ordering::Less => false,
            }
    }

    /// Whether the writer of the letter is done with it: a letter is the last thing an agent
    /// writes in a turn, and that turn must be over. Every session of that agent that was in a
    /// turn when the letter was written may be the writer, so all of them must have ended it,
    /// wherever they work, but for those in another repository. A session whose turn began
    /// later is at work on something else.
    fn turn_is_over(&self, case: &Case) -> bool {
        let written = unix(case.found.written);
        let writer = case
            .found
            .letter
            .as_ref()
            .ok()
            .and_then(|letter| self.config.agent(&letter.from));
        !case.rows.iter().any(|row| {
            let session = &row.session;
            matches!(session.status, Status::Working | Status::Waiting)
                && !session.ended
                && row.view != View::Lost
                && writer.is_none_or(|writer| session.agent == writer)
                && case.project.place(session) != Place::Elsewhere
                && (session.turn_started.is_none_or(|began| began <= written)
                    || works_since(self.journal(), session, written))
        })
    }

    /// The event journal of disp.
    fn journal(&self) -> &[JournalEvent] {
        self.journal
            .get_or_init(|| board::journal(&Paths::from_env(), usize::MAX))
    }

    /// Takes all the steps of the letter that can be taken.
    fn carry(&mut self, case: &mut Case) -> Result<(), Wait> {
        let found = case.found;
        let asked = case.progress.asked.is_some();
        if let Some(unknown) = case.unknown_pull() {
            return Err(unknown);
        }
        // It is the same letter by the name of its file and its pull request, in whatever folder
        // or clone: what went out, or was dropped, may have been a copy.
        let went_out = !asked && self.ledger.went_out_changed(case.key(found));
        // The owner was asked to choose between this version and others, and has sent another.
        if went_out
            && case.progress.told.contains("versions")
            && self.ledger.was_another_asked(case.key(found))
        {
            return self.log(case, Step::Closed, NOT_CHOSEN);
        }
        if !asked && !went_out && !case.around.addresses.is_empty() {
            return Err(Wait::Addresses(case.around.addresses.clone()));
        }
        if !asked && !went_out && case.progress.elsewhere {
            return Err(Wait::Elsewhere);
        }
        if !asked && !went_out && !case.progress.posted {
            let others = self.open_versions(case);
            if !others.is_empty() {
                // The times of the files do not tell which one counts: a copy may be newer
                // than what it was made of.
                let files = others.into_iter().chain([found]);
                let mut files: Vec<_> = files.map(|it| it.path.display().to_string()).collect();
                files.sort();
                return Err(Wait::Versions(files.join(", ")));
            }
        }
        let letter = match &found.letter {
            Ok(letter) => letter,
            Err(wrong) => {
                let text = tr!(
                    "cannot be carried: {wrong}",
                    "нельзя доставить: {wrong}",
                    "не можна доставити: {wrong}"
                );
                return self.hand_over(case, "malformed", &text);
            }
        };
        if went_out {
            let text = tr!(
                "differs from the letter of this name that was delivered or dropped: look at it yourself",
                "отличается от уже доставленного или отменённого письма с тем же именем: посмотри сам",
                "відрізняється від уже доставленого або скасованого листа з тією ж назвою: подивися сам"
            );
            return self.hand_over(case, "changed", &text);
        }
        let pull = self.post(case, letter)?;
        // An earlier letter has been answered, by hand perhaps, or written anew: it goes
        // nowhere else.
        let overtaken = { case.letters.iter() }.any(|other| self.is_overtaken_by(case, other));
        if overtaken && !asked {
            return self.log(case, Step::Closed, "overtaken");
        }
        let later = |name: &Name| name.order(&found.name).is_ge();
        let mut unknown = case.around.unknown.iter();
        if let Some(((path, _), _)) = unknown.find(|(_, name)| later(name)).filter(|_| !asked) {
            return Err(Wait::Newer(path.clone()));
        }
        if letter.name.kind == Kind::Review {
            self.copy(case)?;
        }
        self.route(case, letter, &pull)
    }

    /// What GitHub tells of the pull request now.
    fn ask(&mut self, case: &Case) -> Result<Pull, Wait> {
        let pull = self
            .outside
            .pull(&case.project.top, case.found.name.pr)
            .ok_or(Wait::GitHub)?;
        let number = number_of(case);
        self.ids.insert(number.clone(), pull.id.clone());
        self.pulls.insert(number, (Instant::now(), pull.clone()));
        // Another one is there now: the address leads to another repository since.
        if pull.id != case.pull {
            return Err(Wait::Changed);
        }
        Ok(pull)
    }

    /// Puts the letter on the pull request, unless it is there: the agent may have posted it
    /// itself, or an earlier attempt that GitHub did not confirm. Returns the pull request.
    fn post(&mut self, case: &mut Case, letter: &Letter) -> Result<Pull, Wait> {
        let pr = letter.name.pr;
        // What has been posted is looked up in what GitHub says now.
        let known = self
            .pulls
            .get(&number_of(case))
            .filter(|(at, _)| case.progress.posted && at.elapsed() < PULL_FRESH)
            .map(|(_, pull)| pull.clone());
        let pull = match known {
            Some(pull) => pull,
            None => self.ask(case)?,
        };
        if case.progress.posted {
            return Ok(pull);
        }
        let sha256 = &case.found.sha256;
        if pull
            .comments()
            .any(|comment| letter.is_comment(comment, sha256))
        {
            self.log(case, Step::Posted, "found")?;
            return Ok(pull);
        }
        // GitHub may have taken it without saying so, and it was written anew since.
        let key = case.key(case.found);
        let before = self.ledger.unconfirmed(key).into_iter().find(|sha256| {
            let is_there = |comment: &str| letter::is_marked(comment, sha256);
            pull.comments().any(is_there)
        });
        if let Some(sha256) = before {
            let entry = Entry {
                sha256,
                ..entry(case, case.found, Step::Posted, "found")
            };
            let folder = (!self.state.dry).then(|| folder(case.found));
            let added = self.ledger.append(entry, folder);
            return added.map_or_else(
                |err| Err(Wait::Log(err.to_string())),
                |()| Err(Wait::Changed),
            );
        }
        self.go_on(case)?;
        let text = self.state.scratch("comment.md");
        store::write_atomic(&text, letter.comment(sha256).as_bytes(), 0o600)
            .map_err(|err| Wait::Log(err.to_string()))?;
        let name = &case.project.name;
        self.outside.tell(&format!(
            "post {} to {name} PR #{pr}: {}",
            case.found.file,
            letter.signature()
        ));
        if !case.progress.posting {
            self.log(case, Step::Posting, "")?;
        }
        if !self.outside.comment(&case.project.top, &pull, &text) {
            return Err(Wait::GitHub);
        }
        self.log(case, Step::Posted, "sent")?;
        Ok(pull)
    }

    /// Copies the review to `_docs/___result_review.md`, unless that holds something newer.
    fn copy(&mut self, case: &mut Case) -> Result<(), Wait> {
        if case.progress.copied {
            return Ok(());
        }
        self.go_on(case)?;
        let found = case.found;
        let to = found.top.join("_docs/___result_review.md");
        let failed = |err: &dyn std::fmt::Display| Wait::Log(format!("{}: {err}", to.display()));
        if let Ok(old) = fs::read(&to) {
            if old == found.text {
                return self.log(case, Step::Copied, "found");
            }
            // Of a letter it is known when it was written, also when it was copied later.
            let digest = letter::digest(&old);
            let known = case.letters.iter().find(|other| other.sha256 == digest);
            let at = match known {
                Some(other) => Some(other.written),
                None => fs::metadata(&to).and_then(|meta| meta.modified()).ok(),
            };
            if at.is_some_and(|at| at > found.written) {
                return Ok(());
            }
        }
        self.outside
            .tell(&format!("copy {} to {}", found.file, to.display()));
        if !self.state.dry {
            store::write_atomic(&to, &found.text, 0o644).map_err(|err| failed(&err))?;
            // The copy is as old as the review: a review written since then is newer.
            fs::File::options()
                .write(true)
                .open(&to)
                .and_then(|file| file.set_modified(found.written))
                .map_err(|err| failed(&err))?;
        }
        self.log(case, Step::Copied, "")
    }

    /// Brings the letter to whoever it is for.
    fn route(&mut self, case: &mut Case, letter: &Letter, pull: &Pull) -> Result<(), Wait> {
        let from = &letter.from;
        let last_round = letter.name.round >= self.config.rounds;
        if !pull.is_open() {
            return self.close(case, letter);
        }
        let Some(verdict) = letter.verdict else {
            if letter.name.kind == Kind::Response && last_round {
                let text = tr!(
                    "answers the last review round: you decide",
                    "отвечает на последний раунд ревью: решаешь ты",
                    "відповідає на останній раунд рев'ю: вирішуєш ти"
                );
                return self.hand_over(case, "rounds", &text);
            }
            let reviewer = self
                .config
                .agent(from)
                .and_then(|author| self.config.reviewer(&case.project.name, author));
            let text = match reviewer {
                Some(reviewer) => tr!(
                    "waits for a review by {reviewer}",
                    "ждёт ревью от {reviewer}",
                    "чекає на рев'ю від {reviewer}"
                ),
                None => tr!(
                    "waits for a review, and no reviewer is set for {from}",
                    "ждёт ревью, а ревьюер для {from} не задан",
                    "чекає на рев'ю, а рев'юера для {from} не задано"
                ),
            };
            return self.hand_over(case, "review", &text);
        };
        // The owner who asked for the letter has decided.
        if case.progress.asked.is_none() {
            match verdict {
                Verdict::Stop => {
                    let text = tr!(
                        "is for you to decide",
                        "ждёт твоего решения",
                        "чекає на твоє рішення"
                    );
                    return self.hand_over(case, "stop", &text);
                }
                Verdict::Changes if last_round => {
                    let rounds = self.config.rounds;
                    let text = tr!(
                        "comes after {rounds} rounds: you decide",
                        "пришло после {rounds} раундов: решаешь ты",
                        "надійшло після {rounds} раундів: вирішуєш ти"
                    );
                    return self.hand_over(case, "rounds", &text);
                }
                // The author answers the one and merges after the other.
                Verdict::Changes | Verdict::Ready => {}
            }
        }
        self.wake(case, letter, pull)
    }

    /// Ends a letter of a pull request that is not open any more. Nothing is left to do, unless
    /// a review still asks for something.
    fn close(&mut self, case: &mut Case, letter: &Letter) -> Result<(), Wait> {
        if matches!(letter.verdict, None | Some(Verdict::Ready)) {
            case.told = tr!(
                "the pull request is closed already",
                "PR уже закрыт",
                "PR уже закрито"
            );
            return self.log(case, Step::Closed, "pull request closed");
        }
        let text = tr!(
            "has come, and the pull request is closed already",
            "пришло, а PR уже закрыт",
            "надійшло, а PR уже закрито"
        );
        self.hand_over(case, "pull request closed", &text)
    }

    /// Types the sentence about the review to the author.
    fn wake(&mut self, case: &mut Case, letter: &Letter, pull: &Pull) -> Result<(), Wait> {
        if case.progress.woken {
            return self.log(case, Step::Closed, "woken");
        }
        // GitHub is not asked for a letter that waits for its author.
        self.no_old_programs(case)?;
        let _ = self.reader(case, letter, pull)?;
        // The letter may have waited for hours, and the pull request been merged meanwhile.
        let now = self.ask(case)?;
        if !now.is_open() {
            return self.close(case, letter);
        }
        // Nothing found out before that answer counts after it.
        self.no_old_programs(case)?;
        self.go_on(case)?;
        let author = match self.reader(case, letter, &now)? {
            Ok(author) => author,
            Err((about, text)) => return self.hand_over(case, about, &text),
        };
        self.go_on_at_once(case)?;
        let place = author.session.place.clone();
        let session = author.session.session_id.clone();
        let sentence = sentence(letter, &case.found.path);
        self.outside.tell(&format!(
            "type to {} {} in {place}: {sentence}",
            author.session.agent, author.sid
        ));
        let mut note = PathBuf::new();
        if !self.state.dry {
            let entry = entry(case, case.found, Step::Woken, &session);
            let noted = self.state.begin_typing(&entry);
            note = noted.map_err(|err| Wait::Log(err.to_string()))?;
        }
        let said = self
            .outside
            .say(&session, &sentence, &self.state.scratch("say.txt"));
        // While the outcome is not logged, the note that this letter was being typed stays:
        // the next look then takes it as typed, and does not type it again.
        let outcome = match said {
            Said::Sent => self
                .log(case, Step::Woken, &session)
                .and_then(|()| self.log(case, Step::Closed, "woken")),
            Said::Unsent(why) => self.unconfirmed(case, &why),
            Said::Impossible(why) => {
                // Nothing was typed, whether the owner hears of it now or later.
                self.state.end_typing(&note);
                let text = tr!(
                    "could not be typed to its author: {why}",
                    "не удалось напечатать автору: {why}",
                    "не вдалося надрукувати автору: {why}"
                );
                self.hand_over(case, "impossible", &text)
            }
            Said::Focused => {
                self.state.end_typing(&note);
                return Err(Wait::Focused(place));
            }
            Said::Busy(why) => {
                self.state.end_typing(&note);
                return Err(Wait::Busy(why));
            }
        };
        if outcome.is_ok() {
            self.state.end_typing(&note);
        }
        outcome
    }

    /// Who the letter is typed to now: the author, if there is one with a pane. Or what the owner is
    /// told instead, by its key and in words.
    fn reader(
        &self,
        case: &Case,
        letter: &Letter,
        pull: &Pull,
    ) -> Result<Result<Row, (&'static str, String)>, Wait> {
        let author = match self.author(case, letter, pull)? {
            Ok(author) => author,
            Err(nobody) => return Ok(Err(("no author", nobody))),
        };
        let place = &author.session.place;
        if !place.starts_with("zellij:") || author.session.container.is_some() {
            let text = tr!(
                "its author is in {place}, where nothing can be typed",
                "автор в {place}, туда печатать нельзя",
                "автор у {place}, туди друкувати не можна"
            );
            return Ok(Err(("no pane", text)));
        }
        may_be_woken(&author)?;
        if !agents::in_front(&author.session, &sessions(case)) {
            return Err(Wait::Covered(place.clone()));
        }
        Ok(Ok(author))
    }

    /// Whether the postman ended while it typed this very letter, which is then left to the owner:
    /// it may be in the prompt, sent or not. The note tells which letter it was, and not where its
    /// repository leads now.
    fn recover(&mut self, case: &mut Case) -> Result<bool, Wait> {
        let notes = self
            .state
            .typing()
            .map_err(|err| Wait::Log(err.to_string()))?;
        let key = case.key(case.found);
        let typed: Vec<PathBuf> = notes
            .into_iter()
            .filter(|(_, entry)| self.ledger.is_history_of(key, entry))
            .map(|(note, _)| note)
            .collect();
        // What came of it may be in the log already.
        let is_open = !typed.is_empty() && !case.progress.woken;
        if is_open {
            self.unconfirmed(case, "")?;
        }
        typed.iter().for_each(|note| self.state.end_typing(note));
        Ok(is_open)
    }

    /// The text may be in the author's prompt, sent or not: it is not typed again.
    fn unconfirmed(&mut self, case: &mut Case, why: &str) -> Result<(), Wait> {
        let text = tr!(
            "may wait in the author's prompt unsent, look there: {why}",
            "возможно, ждёт в строке ввода автора неотправленным, посмотри: {why}",
            "можливо, чекає в рядку введення автора невідправленим, подивися: {why}"
        );
        self.hand_over(case, "unconfirmed", &text)
    }

    /// Nothing is typed while a program of disp runs that may change a session without the
    /// lock `disp say` relies on. The owner is told once which to restart; a hook ends by
    /// itself.
    fn no_old_programs(&mut self, case: &mut Case) -> Result<(), Wait> {
        let old = match running::older_than(running::ANNOUNCES) {
            Ok(old) if old.is_empty() => {
                let _ = self.state.set_told_old("");
                return Ok(());
            }
            Ok(old) => old,
            Err(err) => return Err(Wait::Old(err.to_string())),
        };
        let wait = Wait::Old(running::list(&old));
        let stay: Vec<_> = old
            .into_iter()
            .filter(|(program, _)| !program.hook)
            .collect();
        let stay = running::list(&stay);
        if !case.by_hand
            && !stay.is_empty()
            && self.state.told_old() != stay
            && self.outside.notify(&Wait::Old(stay.clone()).why(), "")
        {
            let _ = self.state.set_told_old(&stay);
        }
        Err(wait)
    }

    /// The author's session: the one that wrote the latest request or response of the pull
    /// request, as the journal of disp tells, or the one its conversation goes on in. Who it is
    /// is settled first, whether it can be typed to or not: a letter never goes to another
    /// session because the author's is busy or covered.
    ///
    /// A session may make a pull request from one branch and go on with another, so the branch
    /// decides only when the writer is not known or is closed: the journal does not reach back
    /// that far, or several were at work then. Never a session of the reviewer's agent. Or why
    /// there is nobody to wake.
    fn author(
        &self,
        case: &Case,
        letter: &Letter,
        pull: &Pull,
    ) -> Result<Result<Row, String>, Wait> {
        if let Some(wanted) = case.progress.asked.as_ref().filter(|id| !id.is_empty()) {
            return Ok(case
                .rows
                .iter()
                .find(|row| row.session.session_id == *wanted && !row.session.ended)
                .cloned()
                .ok_or_else(|| {
                    tr!(
                        "cannot go to the session you chose: it is closed",
                        "не доставить в выбранную тобой сессию: она закрыта",
                        "не доставити у вибрану тобою сесію: її закрито"
                    )
                }));
        }
        let reviewer = self.config.agent(&letter.from);
        // The latest request or response of this pull request, and the agent that signed it.
        let last = case
            .letters
            .iter()
            .rev()
            .filter(|other| other.name.pr == letter.name.pr && other.name.kind != Kind::Review)
            .filter(|other| self.counts(case, other))
            .find_map(|other| Some((other.written, other.letter.as_ref().ok()?)));
        let author = last.and_then(|(_, letter)| self.config.agent(&letter.from));
        if author.is_none() && reviewer.is_none() {
            let from = &letter.from;
            return Ok(Err(tr!(
                "has no author to wake: {from} is not a name in postman.toml, and no request tells whose the pull request is",
                "некого будить: имени {from} нет в postman.toml, а чей это PR, не видно ни по одному запросу",
                "нікого будити: імені {from} немає в postman.toml, а чий це PR, не видно з жодного запиту"
            )));
        }
        if author == reviewer {
            let agent = author.unwrap_or_default();
            return Ok(Err(tr!(
                "was written by {agent}, whose own work it reviews: another agent must review it",
                "написано {agent}, а это его собственная работа: ревью должен делать другой агент",
                "написано {agent}, а це його власна робота: рев'ю має робити інший агент"
            )));
        }
        let ours: Vec<&Row> = case
            .rows
            .iter()
            .filter(|row| {
                let agent = row.session.agent.as_str();
                reviewer != Some(agent)
                    && author.is_none_or(|author| author == agent)
                    && case.project.place(&row.session) != Place::Elsewhere
            })
            .collect();
        let mut writers: Vec<&Row> = match (last, author) {
            (Some((written, _)), Some(_)) => ours
                .iter()
                .filter(|row| in_a_turn(self.journal(), &row.session, unix(written)))
                .map(|row| goes_on_in(row, &case.rows))
                .collect(),
            _ => Vec::new(),
        };
        writers.sort_by(|a, b| a.path.cmp(&b.path));
        writers.dedup_by(|a, b| a.path == b.path);
        let on_branch = |row: &&Row| case.project.has_on_branch(&row.session, &pull.branch);
        let is_here = |row: &&Row| case.project.place(&row.session) == Place::Here;
        let open: Vec<&Row> = writers.iter().copied().filter(is_open).collect();
        let candidates: Vec<&Row> = if open.iter().any(on_branch) {
            open.into_iter().filter(on_branch).collect()
        } else if !open.is_empty() && open.len() == writers.len() && open.iter().all(is_here) {
            open
        } else {
            let mut others: Vec<&Row> = ours
                .into_iter()
                .filter(is_open)
                // One that has not had a turn yet has written nothing.
                .filter(|row| row.session.status != Status::Idle || row.session.done_at.is_some())
                .filter(on_branch)
                .collect();
            if !open.is_empty() {
                // The writer may be one that is closed, or one of which nobody knows whether it
                // works in this project: only the owner can tell.
                others.extend(open);
                return Err(several(&others));
            }
            others
        };
        match candidates.as_slice() {
            [] => {
                let branch = &pull.branch;
                Ok(Err(tr!(
                    "has no author to wake: the session that wrote the last request is not known or closed, and no open one is on {branch}; choose one with postman send <letter> <session>",
                    "некого будить: сессия, написавшая последний запрос, неизвестна или закрыта, и нет открытой на {branch}; выбери: postman send <письмо> <сессия>",
                    "нікого будити: сесія, що написала останній запит, невідома або закрита, і немає відкритої на {branch}; вибери: postman send <лист> <сесія>"
                )))
            }
            [row] => Ok(Ok((*row).clone())),
            _ => Err(several(&candidates)),
        }
    }

    /// The letter goes to the owner, and is done.
    fn hand_over(&mut self, case: &mut Case, about: &str, text: &str) -> Result<(), Wait> {
        self.tell_owner(case, about, text)?;
        self.log(case, Step::Closed, about)
    }

    /// Notifies the owner of something about the letter, once. An owner who sent it by hand
    /// reads it at the terminal.
    fn tell_owner(&mut self, case: &mut Case, about: &str, text: &str) -> Result<(), Wait> {
        case.told = text.to_string();
        if case.progress.told.contains(about) {
            return Ok(());
        }
        self.go_on(case)?;
        if !case.by_hand {
            if !case.progress.telling.contains(about) {
                self.log(case, Step::Telling, about)?;
            }
            let Name { pr, round, kind } = case.found.name;
            let (project, what) = (&case.project.name, kind.title());
            let verdict = case.found.letter.as_ref().ok().and_then(|it| it.verdict);
            let verdict = verdict.map_or(String::new(), |it| format!(" ({})", it.name()));
            let sent = self.outside.notify(
                &format!("{project} PR #{pr} · {what} r{round}{verdict} {text}"),
                &case.found.path.to_string_lossy(),
            );
            if !sent {
                return Err(Wait::Unheard);
            }
        }
        self.log(case, Step::Told, about)
    }

    /// Adds a step to the delivery log.
    fn log(&mut self, case: &mut Case, step: Step, detail: &str) -> Result<(), Wait> {
        let added = self.note(case, case.found, step, detail);
        case.progress = self.ledger.progress(case.key(case.found));
        added.map_err(|err| Wait::Log(err.to_string()))
    }

    /// Adds a step of `found`, a letter of the same pull request, to the delivery log. A dry run
    /// leaves the task folders alone.
    fn note(&mut self, case: &Case, found: &Found, step: Step, detail: &str) -> io::Result<()> {
        let entry = entry(case, found, step, detail);
        let folder = (!self.state.dry).then(|| folder(found));
        self.ledger.append(entry, folder)
    }

    /// Whether the next step may be taken, asked right before each. GitHub takes its time, and what
    /// was read before it answered may not be so any more: a letter that has been written anew, or
    /// got company in whatever mailbox, or whose repository leads elsewhere, is looked at anew. The
    /// sessions are read again too. The pause holds from the moment it is asked for, also in the
    /// middle of a letter.
    fn go_on(&mut self, case: &mut Case) -> Result<(), Wait> {
        if self.around_now(case).as_ref() != Some(&case.around) {
            return Err(Wait::Changed);
        }
        case.rows = Rc::new(Board::load().rows());
        self.journal = OnceCell::new();
        self.go_on_at_once(case)
    }

    /// The same without asking any other program, after [`Carrier::go_on`] and what little had to
    /// be asked since.
    fn go_on_at_once(&mut self, case: &Case) -> Result<(), Wait> {
        let (_, letters) = self.boxes_with(case.found.name.pr);
        if letters.iter().map(file).collect::<BTreeSet<File>>() != case.read {
            return Err(Wait::Changed);
        }
        if !case.by_hand && self.state.paused() {
            return Err(Wait::Paused);
        }
        Ok(())
    }
}

/// A line of the log about `found`, a letter of the pull request of `case`.
fn entry(case: &Case, found: &Found, step: Step, detail: &str) -> Entry {
    Entry {
        // The log numbers it.
        n: 0,
        ts: config::now(),
        project: case.project.standing.id().unwrap_or_default().to_string(),
        letter: found.path.to_string_lossy().into_owned(),
        sha256: found.sha256.clone(),
        pull: case.pull.clone(),
        written: unix(found.written),
        step,
        detail: detail.to_string(),
    }
}

/// What the author is told: a sentence of the postman with numbers and a path, nothing of
/// the text of the letter. The names in the path have been checked (`crate::letter`).
///
/// After `ready` the author merges. The sentence names the commit that was reviewed and leaves
/// it to the author whether the head may be merged: what fixes small findings of that very
/// review may stand above the commit, and anything else needs another round.
fn sentence(letter: &Letter, path: &Path) -> String {
    let Name { pr, round, kind } = letter.name;
    let (what, path) = (kind.title(), path.display());
    if letter.verdict == Some(Verdict::Ready) {
        let commit = letter.short_commit();
        return format!(
            "{what} r{round} of PR #{pr} is in {path}. It is ready at {commit}: merge it as \
             AGENT_PROTOCOL.md section 7 says."
        );
    }
    format!(
        "{what} r{round} of PR #{pr} is in {path}. Answer it as AGENT_PROTOCOL.md section 5 says."
    )
}

/// Whether the author may be woken: its turn is over. A session that has failed or hangs is
/// the owner's.
fn may_be_woken(author: &Row) -> Result<(), Wait> {
    let label = || author.view.label().to_string();
    match (author.view, author.session.status) {
        (View::Err | View::Stuck | View::Lost, _) => Err(Wait::Failed(label())),
        (_, Status::Done) => Ok(()),
        _ => Err(Wait::Busy(label())),
    }
}

/// All sessions with their files, as `disp::agents` takes them.
fn sessions(case: &Case) -> Vec<(PathBuf, Session)> {
    case.rows
        .iter()
        .map(|row| (row.path.clone(), row.session.clone()))
        .collect()
}

/// The letter waits until the owner chooses one of the sessions.
fn several(rows: &[&Row]) -> Wait {
    Wait::Several(
        rows.iter()
            .map(|row| format!("{} {} ({})", row.session.agent, row.sid, row.session.place))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// Whether the session is open and its conversation has not gone on in another one.
fn is_open(row: &&Row) -> bool {
    !row.session.ended && !agents::exited(&row.session) && !handover::moved(&row.session)
}

/// The session in which the conversation of `row` goes on now: Claude Code moves one that is
/// sent to the background. `row` itself when it has not moved, and when disp does not know
/// the next one.
fn goes_on_in<'a>(row: &'a Row, rows: &'a [Row]) -> &'a Row {
    let mut now = row;
    // Two sessions that name each other would never end.
    for _ in 0..rows.len() {
        let next = handover::successor(&now.session).and_then(|id| {
            rows.iter()
                .find(|row| row.session.agent == now.session.agent && row.session.session_id == id)
        });
        match next {
            Some(next) => now = next,
            None => break,
        }
    }
    now
}

/// Whether a status in the journal is one of a turn that goes on.
fn busy(status: &str) -> bool {
    status == Status::Working.as_str() || status == Status::Waiting.as_str()
}

/// The entries of the journal about the session.
fn entries_of<'a>(
    journal: &'a [JournalEvent],
    session: &'a Session,
) -> impl DoubleEndedIterator<Item = &'a JournalEvent> {
    journal
        .iter()
        .filter(|event| event.sid == session.session_id && event.agent == session.agent)
}

/// Whether the session was in a turn at the moment `at`. The journal counts whole seconds, so
/// a turn that ended in the same one was going on.
fn in_a_turn(journal: &[JournalEvent], session: &Session, at: i64) -> bool {
    entries_of(journal, session)
        .rfind(|event| event.ts <= at)
        .is_some_and(|event| busy(&event.to) || (event.ts == at && busy(&event.from)))
}

/// Whether the session, at work now, has been so since the moment `at` without a break. What a
/// person adds while an agent works begins a turn in the record of the session, but the agent
/// has not finished what it was doing.
fn works_since(journal: &[JournalEvent], session: &Session, at: i64) -> bool {
    in_a_turn(journal, session, at)
        && entries_of(journal, session)
            .filter(|event| event.ts >= at)
            .all(|event| busy(&event.to))
}

/// The pull request of the letter, by its address.
fn number_of(case: &Case) -> Number {
    let address = case.project.standing.id().unwrap_or_default();
    (address.to_string(), case.found.name.pr)
}

/// The file of the letter and the digest of what is in it.
fn file(found: &Found) -> File {
    (found.path.clone(), found.sha256.clone())
}

/// Whether the file has been left alone for long enough to be read.
fn is_settled(found: &Found) -> bool {
    found.written + SETTLED <= moment(config::now())
}

/// The task folder of a letter.
fn folder(found: &Found) -> &Path {
    found.path.parent().unwrap_or(Path::new("."))
}

/// The letter as it stands in the queue.
fn waiting(case: &Case, wait: &Wait, since: i64) -> Waiting {
    let found = case.found;
    Waiting {
        letter: found.path.clone(),
        sha256: found.sha256.clone(),
        project: case.project.name.clone(),
        pr: found.name.pr,
        round: found.name.round,
        kind: found.name.kind.title().to_lowercase(),
        reason: wait.key().to_string(),
        why: wait.why(),
        since,
    }
}

/// The moment in unix seconds.
fn unix(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |at| i64::try_from(at.as_secs()).unwrap_or(i64::MAX))
}

/// The moment `at`, in unix seconds.
fn moment(at: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(u64::try_from(at).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_letter_that_waits_for_long_is_tried_less_often() {
        let again = |wait: Wait, waited| wait.again(waited).as_secs();
        let focused = || Wait::Focused(String::new());
        assert_eq!(again(focused(), 0), 5);
        assert_eq!(again(focused(), 60), 15);
        assert_eq!(again(focused(), 36_000), 30);
        // The clock was set back.
        assert_eq!(again(focused(), -100), 5);
        assert_eq!(again(Wait::GitHub, 0), 60);
        assert_eq!(again(Wait::Unheard, 0), 60);
    }
}
