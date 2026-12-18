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
//!
//! What cannot be read is not taken for what is not there: a letter, a folder, a record of a
//! session, a line of the journal. It may be what the next step depends on, so that step waits
//! ([`Carrier::doubt`]). What was known once tells at most what to ask about, not the answer, and
//! nothing ends a letter before GitHub has been asked at this look ([`Carrier::confirm`]).
//!
//! The owner who sends a letter decides past what there is at that moment ([`Entry::past`]), and past
//! nothing that comes later. The last word counts ([`Ledger::overruled`]).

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
use disp::detect::base_name;
use disp::handover;
use disp::model::{Session, Status, View};
use disp::running;
use disp::store::{self, JournalEvent};
use disp::tr;

use crate::config::Config;
use crate::ledger::{DROPPED, Entry, Key, Ledger, NOT_CHOSEN, OVERTAKEN, Progress, Step};
use crate::letter::{self, Found, Kind, Letter, Name, Rank, Shut, Verdict, Wrong, known_as};
use crate::outside::{Outside, Pull, Said};
use crate::project::{self, Mailboxes, Places, Project, Standing};
use crate::repository::Place;
use crate::state::{State, Trouble, Waiting};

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
    /// Its mailbox, a session, or what its address leads to has changed since it was read.
    Changed,
    /// This letter may be about the same pull request, and nobody knows.
    Newer(PathBuf),
    /// This cannot be read, and may tell something else. And why.
    Unread(PathBuf, String),
    /// Not all that disp knows of the sessions can be read.
    Sessions(String),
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
            Wait::Unread(..) => "unread",
            Wait::Sessions(_) => "sessions",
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
                "the letters, the sessions, or where the repository leads have just changed",
                "письма, сессии или адрес репозитория только что изменились",
                "листи, сесії або адреса репозиторію щойно змінилися"
            ),
            Wait::Newer(letter) => tr!(
                "nobody knows whether {} belongs to the same pull request: put that one right, or choose with postman send <letter> or postman drop <letter>",
                "неизвестно, не из этого ли PR письмо {}: разберись с ним или выбери: postman send <письмо> или postman drop <письмо>",
                "невідомо, чи не з цього PR лист {}: розберися з ним або вибери: postman send <лист> чи postman drop <лист>",
                letter.display()
            ),
            Wait::Unread(path, why) => tr!(
                "{} cannot be read ({why}): put that right, or choose with postman send <letter> or postman drop <letter>",
                "{} не читается ({why}): исправь это или выбери: postman send <письмо> или postman drop <письмо>",
                "{} не читається ({why}): виправ це або вибери: postman send <лист> чи postman drop <лист>",
                path.display()
            ),
            Wait::Sessions(what) => tr!(
                "no letter goes to an agent while what disp knows of the sessions cannot be read: {what}",
                "письма не идут агентам, пока не читается то, что disp знает о сессиях: {what}",
                "листи не йдуть агентам, доки не читається те, що disp знає про сесії: {what}"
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
            // Told once for all letters.
            Wait::Old(_) | Wait::Sessions(_) | Wait::Log(_) => None,
            Wait::GitHub => (now - since >= GITHUB_SILENT).then_some("silent"),
            Wait::Repository(_) => (now - since >= GITHUB_SILENT).then_some("repository"),
            Wait::Newer(_) => (now - since >= GITHUB_SILENT).then_some("newer"),
            Wait::Unread(..) => (now - since >= GITHUB_SILENT).then_some("unread"),
            Wait::Elsewhere => Some("elsewhere"),
            Wait::Addresses(_) => Some("addresses"),
            Wait::Versions(_) => Some("versions"),
            Wait::Focused(_) | Wait::Busy(_) => Some("waits"),
            Wait::Covered(_) => Some("covered"),
            Wait::Failed(_) => Some("failed"),
            Wait::Several(_) => Some("several"),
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
    /// The letters of its pull request, each with when it was written: that tells which one is the
    /// last.
    letters: BTreeSet<(File, SystemTime)>,
    /// The mailboxes of other addresses that may be about the same pull request, each with its
    /// letters of this number ([`known_as`]) and the directories that cannot be looked into: GitHub
    /// tells whether they are.
    others: BTreeMap<Mailbox, BTreeSet<String>>,
    /// What may belong to the same pull request and lies in other mailboxes, or cannot be looked
    /// into.
    beside: BTreeMap<File, Beside>,
    /// How often the log of a task folder has told something ([`Ledger::read_beside`]).
    logs: usize,
}

/// Where `gh` is run for a mailbox, and its address.
type Mailbox = (PathBuf, String);

/// Something beside the letters of a pull request: a letter with the same number in another mailbox
/// that may be of the same repository, or a directory that cannot be looked into, with the reason in
/// the place of the digest.
#[derive(Debug, PartialEq, Eq)]
struct Beside {
    /// What the name of the letter tells, and when it was written. `None` for a directory: there
    /// may be any letter in it.
    letter: Option<(Name, SystemTime)>,
    /// The address of that mailbox, if it has a single one.
    at: Option<String>,
}

/// A letter of a pull request, as its file tells, or the log alone.
struct Signed {
    name: Name,
    path: PathBuf,
    written: SystemTime,
    /// Who has signed it; empty when nobody knows.
    from: String,
    /// Whether the owner has decided past it.
    is_past: bool,
    /// Whether it is of the pull request for certain ([`ledger::Known::is_sure`]).
    is_sure: bool,
}

impl Signed {
    /// Where it stands among the letters of its pull request.
    fn rank(&self) -> Rank<'_> {
        letter::rank(self.name, self.written, &self.path)
    }
}

/// A file that holds the same as a letter.
struct Twin<'a> {
    found: &'a Found,
    /// Whether it is known to be a copy of it. Else nobody knows whether it is.
    is_copy: bool,
    /// The address of its mailbox, if it has a single one.
    at: Option<&'a str>,
}

/// What disp knows of the sessions at one moment.
struct Records {
    rows: Vec<Row>,
    /// What is there and cannot be read.
    unread: Vec<PathBuf>,
    /// The event journal, read when it is first asked for. Or why it cannot be read.
    journal: OnceCell<Result<Vec<JournalEvent>, String>>,
}

impl Records {
    /// As they are now.
    fn now() -> Rc<Records> {
        let (rows, mut unread) = Board::load().records();
        // A record that does not tell whose it is may be that of anybody.
        let (rows, nobody): (Vec<Row>, Vec<Row>) = { rows.into_iter() }
            .partition(|row| !row.session.agent.is_empty() && !row.session.session_id.is_empty());
        unread.extend(nobody.into_iter().map(|row| row.path));
        let journal = OnceCell::new();
        Rc::new(Records {
            rows,
            unread,
            journal,
        })
    }

    /// The event journal of disp, when all records of the sessions can be read, too: one of which
    /// nobody knows may be that of the writer, or of the author.
    fn journal(&self) -> Result<&[JournalEvent], Wait> {
        if let Some(unread) = self.unread.first() {
            return Err(Wait::Sessions(unread.display().to_string()));
        }
        let journal = self.events().as_deref();
        journal.map_err(|why| Wait::Sessions(why.clone()))
    }

    fn events(&self) -> &Result<Vec<JournalEvent>, String> {
        self.journal.get_or_init(|| {
            let paths = Paths::from_env();
            board::read_journal(&paths)
                .map_err(|err| format!("{}: {err}", paths.events().display()))
        })
    }

    /// Whether these, read now, tell the same of who works where, and on what turn, as `before`.
    /// The journal is compared when something was judged by it.
    fn agree_with(&self, before: &Records) -> bool {
        let told = |row: &Row| {
            let it = &row.session;
            let what = (it.status, it.ended, it.turn_started, it.done_at, row.view);
            let dirs = (it.cwd.clone(), it.root.clone(), it.project.clone());
            let place = (it.place.clone(), it.container.clone(), it.branch.clone());
            let process = (it.process, it.transcript.clone());
            let name = (row.path.clone(), it.session_id.clone());
            (name, what, dirs, place, process)
        };
        let is_same = { self.rows.iter().map(told) }.eq(before.rows.iter().map(told));
        is_same && self.unread == before.unread && { before.journal.get() }
            .is_none_or(|events| events == self.events())
    }
}

/// At which pull request the owner did not want a letter carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dropped {
    /// At the one it is about now.
    Here,
    /// At another one, where its address led then, or nobody knows at which: GitHub was silent.
    Elsewhere,
}

/// A letter and all that is known about it while its steps are taken.
struct Case<'a> {
    /// All projects with their letters.
    projects: &'a [(Project, Vec<Found>)],
    project: &'a Project,
    /// What GitHub knows its pull request by; empty while that is not known.
    pull: String,
    around: Around,
    /// The addresses beside that lead to other pull requests, as GitHub has told for this step.
    apart: BTreeSet<String>,
    /// The files with letters of the number, in whatever mailbox, and the directories that could not
    /// be looked into, as they were last read.
    read: Glance,
    /// All letters of the project.
    letters: &'a [Found],
    records: Rc<Records>,
    found: &'a Found,
    progress: Progress,
    /// The owner waits for the outcome at a terminal (`postman send`): nobody is notified,
    /// and the pause does not hold the letter back.
    by_hand: bool,
    /// What the owner was last told about the letter.
    told: String,
    /// What GitHub has told of the pull request at this look.
    now: Option<Pull>,
}

impl Case<'_> {
    /// Whether the owner knew of what `past` names when they sent the letter: another letter
    /// ([`known_as`]), or a directory that could not be looked into. They have decided past it.
    fn is_past(&self, past: &str) -> bool {
        self.progress.past.contains(past)
    }

    /// What lies in other mailboxes, or cannot be read, and is not known to be about another pull
    /// request.
    fn beside(&self) -> impl Iterator<Item = (&File, Option<(Name, SystemTime)>)> {
        let is_apart = |it: &Beside| it.at.iter().any(|address| self.apart.contains(address));
        { self.around.beside.iter() }
            .filter(move |(_, it)| !is_apart(it))
            .map(|(file, it)| (file, it.letter))
    }

    /// A folder that cannot be looked into, or a log that cannot be read: it may tell that the owner has
    /// dropped this letter, or one that would end it. When they have decided past it that was for this
    /// one to go out, so it still `ends` nothing.
    fn shut(&self, ends: bool) -> Option<Wait> {
        // It has the reason in the place of the digest.
        { self.beside().filter(|(_, letter)| letter.is_none()) }
            .find(|((path, _), _)| ends || !self.is_past(&path.to_string_lossy()))
            .map(|((path, why), _)| Wait::Unread(path.clone(), why.clone()))
    }

    /// What there is now for the owner to decide past: the letters of the pull request, and what
    /// the letter is judged by besides. What is known to be about another pull request is no matter
    /// of theirs, and neither is what lies in another repository.
    fn past(&self) -> Vec<String> {
        let own = { self.letters.iter() }
            .filter(|other| other.name.pr == self.found.name.pr)
            .map(|other| known_as(&other.path, &other.sha256));
        let others = { self.around.others.iter() }
            .filter(|((_, address), _)| !self.apart.contains(address))
            .flat_map(|(_, what)| what.iter().cloned());
        // Of the mailboxes with an address these are among the others.
        let beside = { self.around.beside.iter() }
            .filter(|(_, it)| it.at.is_none())
            .map(|((path, what), it)| match it.letter {
                Some(_) => known_as(path, what),
                None => path.to_string_lossy().into_owned(),
            });
        let all: BTreeSet<String> = own.chain(others).chain(beside).collect();
        all.into_iter().collect()
    }

    /// `found`, a letter of the same pull request, as it is looked up in the log.
    fn key<'b>(&'b self, found: &'b Found) -> Key<'b> {
        Key {
            found,
            project: self.project.standing.id().unwrap_or_default(),
            pull: &self.pull,
        }
    }

    /// The letter as it stands in the queue.
    fn waiting(&self, wait: &Wait, since: i64) -> Waiting {
        waiting(self.found, &self.project.name, wait, since)
    }

    /// Whether GitHub does not tell now which pull request the address leads to.
    fn is_untold(&self) -> bool {
        matches!(self.project.standing, Standing::At(_)) && self.pull.is_empty()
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

/// What lay in mailboxes: the files, each with its time, and what could not be looked into.
type Glance = (BTreeSet<(File, SystemTime)>, BTreeSet<Shut>);

/// Why the postman has not done what the owner asked for.
enum Halt {
    /// The letter waits now.
    Waits(Wait),
    /// Nothing more comes of it. The reason for a person.
    Ends(String),
}

impl From<Wait> for Halt {
    fn from(wait: Wait) -> Halt {
        Halt::Waits(wait)
    }
}

/// Carries letters.
pub struct Carrier {
    config: Config,
    state: State,
    outside: Outside,
    ledger: Ledger,
    /// What GitHub told of a pull request, and when.
    pulls: HashMap<Number, (Instant, Pull)>,
    /// What GitHub knows the pull requests by, as it has told this postman, and when.
    ids: HashMap<Number, (Instant, String)>,
    /// When GitHub was last asked what it knows a pull request by, and did not answer.
    silent: HashMap<Number, Instant>,
    /// When a letter is to be tried again.
    retry: HashMap<File, Instant>,
    /// The files with which nothing is left to be done, and what the log told of each then
    /// ([`Ledger::told`]).
    done: HashMap<File, u64>,
    places: Rc<Places>,
    /// The directories of the mailboxes that could not be looked into when they were last read.
    shut: Vec<Shut>,
    /// The letters that waited at the last look.
    waiting: Vec<Waiting>,
    /// Why nobody knows which letters were being typed when the postman last ended.
    unsettled: Option<String>,
    /// When the owner could not be told of what is wrong.
    unheard: Option<Instant>,
}

impl Carrier {
    /// A postman with the given settings and state.
    pub fn new(config: Config, state: State, outside: Outside) -> Carrier {
        Carrier {
            config,
            state,
            outside,
            // It is read whenever something is to be done.
            ledger: Ledger::default(),
            pulls: HashMap::new(),
            ids: HashMap::new(),
            silent: HashMap::new(),
            retry: HashMap::new(),
            done: HashMap::new(),
            places: Rc::default(),
            shut: Vec::new(),
            waiting: Vec::new(),
            unsettled: None,
            unheard: None,
        }
    }

    /// Reads the log anew, and what waits, and puts into the log what the postman was typing when
    /// it last ended.
    fn begin(&mut self) -> Result<(), String> {
        let wrong = |err: io::Error| Wait::Log(err.to_string()).why();
        self.ledger = self.state.ledger().map_err(wrong)?;
        self.waiting = self.state.queue().map_err(wrong)?;
        self.unsettled = self.recall().err().map(|err| err.to_string());
        Ok(())
    }

    /// Nobody knows what came of a typing in the middle of which the postman ended. The log keeps
    /// that for the letter it was, under the name and the pull request it had then.
    fn recall(&mut self) -> io::Result<()> {
        for (note, entry) in self.state.typing()? {
            let folder = Path::new(&entry.letter).parent().map(Path::to_path_buf);
            let folder = folder.filter(|folder| folder.is_dir());
            if let Some(folder) = &folder {
                self.ledger.include(folder)?;
            }
            if !self.ledger.knows_typing(&entry) {
                let folder = folder.filter(|_| !self.state.dry);
                let typing = Entry {
                    step: Step::Typing,
                    ..entry
                };
                self.ledger.append(typing, folder.as_deref())?;
            }
            self.state.end_typing(&note);
        }
        Ok(())
    }

    /// Looks through the mailboxes of all known projects once, takes what steps can be
    /// taken, and keeps what waits in the queue.
    pub fn look(&mut self) -> Result<(), String> {
        let _turn = self.state.turn()?;
        let begun = self.begin().and_then(|()| {
            let since = self.state.since(config::now());
            since.map_err(|err| err.to_string())
        });
        let since = match begun {
            Ok(since) => since,
            Err(wrong) => {
                // Nobody knows what became of any letter.
                self.tell_of(BTreeSet::from([wrong.clone()]))?;
                return Err(wrong);
            }
        };
        let records = Records::now();
        let boxes = self.boxes(&records.rows);
        let letters = self.letters(&boxes);
        let unseen = self.unseen(&letters, &boxes);
        let unread = self.unread(&letters, &boxes, since);
        // While no letter has anything left to be done, git need not be asked about them.
        if !letters.iter().any(|found| self.may_be_due(found, since)) {
            return self.keep(Vec::new(), unseen, unread, &records);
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
        let records = Records::now();
        let earlier = self.waiting.clone();
        let projects = self.in_order(projects);
        let mut queue: Vec<Waiting> = Vec::new();
        let mut at_home: HashMap<&str, (usize, &Found)> = HashMap::new();
        for (at, (project, letters)) in projects.iter().enumerate() {
            // A letter copied to another folder or clone is the same letter.
            let mut seen = HashSet::new();
            for found in letters {
                if self.is_done(found) || !seen.insert((found.name.pr, found.sha256.clone())) {
                    continue;
                }
                let mut is_noted = true;
                if let Some((home, original)) = at_home.get(found.sha256.as_str())
                    && !self.ledger.knows_file(found)
                {
                    self.identify(&projects[*home].0, found.name.pr);
                    let mut case = self.case(&projects, *home, original, &records);
                    let _ = self.look_up(&mut case);
                    is_noted = self.note_later_copies(&case).unwrap_or(false);
                }
                // A repository without an address has no pull requests of its own, so what lies
                // there is a copy.
                if matches!(project.standing, Standing::Nowhere(_))
                    && at_home.contains_key(found.sha256.as_str())
                {
                    if is_noted && !queue.iter().any(|item| item.sha256 == found.sha256) {
                        self.set_done(found);
                    }
                    continue;
                }
                let mut case = self.case(&projects, at, found, &records);
                let before = earlier.iter().find(|item| {
                    item.sha256 == found.sha256
                        && case.copies().any(|copy| copy.path == item.letter)
                });
                queue.extend(self.look_at(&mut case, since, before));
            }
            if matches!(project.standing, Standing::At(_)) {
                for found in letters {
                    at_home.entry(&found.sha256).or_insert((at, found));
                }
            }
        }
        self.keep(queue, unseen, unread, &records)
    }

    /// Keeps the letters that wait, those that are `unseen`, and as they were those `unread` with
    /// which nothing was done at this look. The owner is told once of what is no matter of one
    /// letter, and of a letter nobody can look at.
    fn keep(
        &mut self,
        mut queue: Vec<Waiting>,
        unseen: Vec<Waiting>,
        unread: Vec<(Waiting, Found)>,
        records: &Records,
    ) -> Result<(), String> {
        for (item, found) in unread {
            let is_there = queue.iter().any(|other| other.letter == item.letter);
            if !is_there && self.ledger.progress(by_file(&found)).closed.is_none() {
                queue.push(item);
            }
        }
        let common = [Wait::Sessions, Wait::Log].map(|wait| wait(String::new()).key());
        let unread =
            { records.unread.first() }.map(|path| Wait::Sessions(path.display().to_string()).why());
        let what: BTreeSet<String> = { queue.iter() }
            .filter(|item| common.contains(&item.reason.as_str()))
            .chain(&unseen)
            .map(|item| item.why.clone())
            .chain(unread)
            .collect();
        queue.extend(unseen);
        self.tell_of(what)?;
        self.state.set_queue(&queue).map_err(|err| err.to_string())
    }

    /// Tells the owner once of each thing that is wrong, when it has been so for long.
    fn tell_of(&mut self, what: BTreeSet<String>) -> Result<(), String> {
        let now = config::now();
        let is_soon = |at: &Instant| at.elapsed() < GITHUB_AGAIN;
        let may_tell = !self.state.paused() && !self.unheard.as_ref().is_some_and(is_soon);
        let earlier = self.state.troubles();
        let mut troubles = Vec::new();
        for what in what {
            let known = earlier.iter().find(|trouble| trouble.what == what);
            let mut trouble = known.cloned().unwrap_or(Trouble {
                what,
                since: now,
                told: false,
            });
            if !trouble.told && now - trouble.since >= GITHUB_SILENT && may_tell {
                trouble.told = self.outside.notify(&trouble.what, "");
                self.unheard = (!trouble.told).then(Instant::now);
            }
            troubles.push(trouble);
        }
        let kept = self.state.set_troubles(&troubles);
        kept.map_err(|err| err.to_string())
    }

    /// The letters that waited, are not among `letters`, the ones in `boxes`, and are not known to
    /// be gone. Those the settings skip now are no matter of the postman.
    fn unseen(&self, letters: &[Found], boxes: &Mailboxes) -> Vec<Waiting> {
        let is_seen = |item: &Waiting| letters.iter().any(|found| found.path == item.letter);
        let is_skipped = |item: &Waiting| {
            let mut boxes = boxes.iter();
            boxes.any(|(place, main)| {
                item.letter.starts_with(place) && project::is_skipped(main, &self.config)
            })
        };
        { self.waiting.iter().cloned() }
            .filter(|item| !is_seen(item) && !is_skipped(item))
            .filter_map(|item| {
                let mut shut = self.shut.iter();
                let why = match shut.find(|shut| item.letter.starts_with(&shut.dir)) {
                    Some(shut) => shut.why.clone(),
                    None => why_unseen(&item.letter)?,
                };
                let wait = Wait::Unread(item.letter.clone(), why);
                Some(Waiting {
                    reason: wait.key().to_string(),
                    why: wait.why(),
                    ..item
                })
            })
            .collect()
    }

    /// The letters that waited, with their files among `letters` that cannot be read, or have just
    /// been written and are not read yet. What becomes of them is not known before that. So it is with
    /// a letter that has just come, in one of the mailboxes `boxes` after the first start `since`: what
    /// has led to it may be gone at the next look.
    fn unread(
        &self,
        letters: &[Found],
        boxes: &Mailboxes,
        since: SystemTime,
    ) -> Vec<(Waiting, Found)> {
        let unread = letters.iter().filter_map(|found| {
            let is_new = found.written >= since && !self.ledger.knows(&found.sha256);
            let item = match self.waiting.iter().find(|item| item.letter == found.path) {
                Some(item) if !is_settled(found) || found.is_unread() => item.clone(),
                None if !is_settled(found) && is_new => {
                    let main = boxes.get(&found.top).unwrap_or(&found.top);
                    let name = base_name(&main.to_string_lossy());
                    waiting(found, &name, &Wait::Writing, config::now())
                }
                _ => return None,
            };
            Some((item, found.clone()))
        });
        unread.collect()
    }

    /// The mailboxes there are: those of the projects the sessions `rows` work in and of the
    /// settings, and those in which letters wait, or have not ended as the log tells.
    fn boxes(&self, rows: &[Row]) -> Mailboxes {
        let waiting = self.waiting.iter().map(|item| item.letter.clone());
        let open = { self.ledger.open().into_iter() }
            .filter(|path| !matches!(fs::symlink_metadata(path), Err(err) if is_gone(&err)));
        project::mailboxes(rows, &self.config, waiting.chain(open))
    }

    /// The letter `found` of the project at the place `at` in `projects`, before it is looked at.
    fn case<'a>(
        &self,
        projects: &'a [(Project, Vec<Found>)],
        at: usize,
        found: &'a Found,
        records: &Rc<Records>,
    ) -> Case<'a> {
        let (project, letters) = &projects[at];
        Case {
            projects,
            project,
            pull: self.pull_id(project, found.name.pr),
            around: Around {
                standing: project.standing.clone(),
                letters: BTreeSet::new(),
                others: BTreeMap::new(),
                beside: BTreeMap::new(),
                logs: 0,
            },
            apart: BTreeSet::new(),
            read: Glance::default(),
            letters,
            records: Rc::clone(records),
            found,
            progress: Progress::default(),
            by_hand: false,
            told: String::new(),
            now: None,
        }
    }

    /// The letters in all mailboxes but those the settings skip by name, and the logs that lie
    /// with them.
    fn letters(&mut self, boxes: &Mailboxes) -> Vec<Found> {
        let tops = boxes
            .iter()
            .filter(|(_, main)| !project::is_skipped(main, &self.config))
            .map(|(place, _)| place);
        let mail = letter::mailbox(tops);
        self.shut = mail.shut;
        for (top, log) in mail.logs {
            // It may tell of a letter that is gone, and of one in whatever folder.
            let dir = log.parent().unwrap_or(&log);
            if let Err(err) = self.ledger.include(dir) {
                let why = err.to_string();
                self.shut.push(Shut { top, dir: log, why });
            }
        }
        for found in &mail.letters {
            // Also that there is none. One that cannot be read is told of when the letter has its
            // turn.
            let _ = self.ledger.include(folder(found));
        }
        for folder in self.ledger.folders() {
            // One that is not there any more tells nothing now.
            let _ = self.ledger.include(&folder);
        }
        mail.letters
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
                if let Some(at) = known.filter(|at| *at < nanos(found.written)) {
                    found.written = UNIX_EPOCH + Duration::from_nanos(at.unsigned_abs());
                }
            }
            letter::sort(letters);
        }
        projects
    }

    /// What the letters of the pull request `number` of `project`, one of `projects`, are judged by.
    fn around(&self, projects: &[(Project, Vec<Found>)], project: &Project, number: u64) -> Around {
        let is_own = |other: &Project| other.boxes == project.boxes;
        let ours: Vec<&Found> = { projects.iter() }
            .filter(|(other, _)| is_own(other))
            .flat_map(|(_, letters)| letters)
            .filter(|found| found.name.pr == number)
            .collect();
        let since = self.state.started();
        let is_ours = |found: &Found| match &since {
            Ok(since) => since.is_some_and(|since| found.written >= since),
            Err(_) => true,
        };
        let pull = self.pull_id(project, number);
        let mut others = BTreeMap::new();
        let mut beside = BTreeMap::new();
        for (other, theirs) in projects {
            let shut: Vec<&Shut> = { self.shut.iter() }
                .filter(|shut| other.boxes.contains(&shut.top))
                .collect();
            let theirs: Vec<&Found> = { theirs.iter() }
                .filter(|found| !is_own(other) && found.name.pr == number)
                // What was carried by hand before the first start says nothing.
                .filter(|found| is_ours(found) || self.ledger.knows(&found.sha256))
                // Nor does one the owner does not want carried for this pull request, be it that the
                // mailbox is about it now.
                .filter(|found| self.dropped(other, found, &pull) != Some(Dropped::Here))
                .collect();
            let news = { theirs.iter() }
                // A copy is no other letter. One that begins as a copy of an earlier one is.
                .filter(|found| {
                    let is_copy =
                        |it: &&Found| (&it.sha256, it.name) == (&found.sha256, found.name);
                    !ours.iter().any(is_copy)
                })
                .map(|found| (file(found), Some((found.name, found.written))));
            let dirs = { shut.iter() }.map(|shut| ((shut.dir.clone(), shut.why.clone()), None));
            let all: Vec<(File, Option<(Name, SystemTime)>)> = dirs.chain(news).collect();
            let at = match &other.standing {
                Standing::At(address) if !is_own(other) => Some(address.clone()),
                _ => None,
            };
            // That it was the same pull request once is a reason to ask, whatever the histories are
            // and whatever the answer was last time.
            let was_same = { at.iter() }.any(|at| {
                let told = self.ids.get(&(at.clone(), number));
                told.is_some_and(|(_, id)| *id == pull) || self.ledger.was_pull(at, number, &pull)
            });
            // Git is asked about the history only when there is something it matters for.
            let is_there = !all.is_empty() || !theirs.is_empty();
            if !is_there || !is_own(other) && !was_same && !project.may_be(other) {
                continue;
            }
            if let Some(at) = at.clone() {
                let theirs = theirs.iter().map(|it| known_as(&it.path, &it.sha256));
                let dirs = { shut.iter() }.map(|shut| shut.dir.to_string_lossy().into_owned());
                others.insert((other.top.clone(), at), theirs.chain(dirs).collect());
            }
            beside.extend(all.into_iter().map(|(file, letter)| {
                let at = at.clone();
                (file, Beside { letter, at })
            }));
        }
        Around {
            standing: project.standing.clone(),
            letters: ours.into_iter().map(dated).collect(),
            others,
            beside,
            logs: self.ledger.read_beside(),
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
        case.read = self.glance(&letters);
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
        let mut boxes = self.boxes(&Board::load().rows());
        let mut letters = self.letters(&boxes);
        letters.retain(|found| found.name.pr == number);
        // One the settings skip by name has no letters here, and takes its other clones along.
        boxes.retain(|place, main| {
            project::is_skipped(main, &self.config)
                || letters.iter().any(|found| found.top == *place)
                || self.shut.iter().any(|shut| shut.top == *place)
        });
        (boxes, letters)
    }

    /// The files of the letters, with the directories that could not be looked into.
    fn glance(&self, letters: &[Found]) -> Glance {
        let files = letters.iter().map(dated).collect();
        (files, self.shut.iter().cloned().collect())
    }

    /// What GitHub knows the pull request `number` of the project by; empty when that is not
    /// known.
    fn pull_id(&self, project: &Project, number: u64) -> String {
        let Standing::At(address) = &project.standing else {
            return String::new();
        };
        let told = self.told(&(address.clone(), number));
        told.map(|(_, id)| id.clone()).unwrap_or_default()
    }

    /// What GitHub has told of the pull request `key`, and when. `None` also when it was asked again
    /// since and did not answer: it may lead elsewhere now.
    fn told(&self, key: &Number) -> Option<&(Instant, String)> {
        { self.ids.get(key) }.filter(|_| !self.silent.contains_key(key))
    }

    /// Asks GitHub what it knows the pull request `number` of the project by, unless it has told,
    /// or been silent just now.
    fn identify(&mut self, project: &Project, number: u64) {
        let Standing::At(address) = &project.standing else {
            return;
        };
        let key = (address.clone(), number);
        let just_asked = |at: &Instant| at.elapsed() < GITHUB_AGAIN;
        if self.told(&key).is_some() || self.silent.get(&key).is_some_and(just_asked) {
            return;
        }
        self.ask_id(&project.top, key);
    }

    /// Asks GitHub in the directory `top` what it knows a pull request by.
    fn ask_id(&mut self, top: &Path, key: Number) -> Option<String> {
        let told = self.outside.pull(top, key.1);
        let now = Instant::now();
        let Some(pull) = told else {
            self.silent.insert(key, now);
            return None;
        };
        let id = pull.id.clone();
        self.silent.remove(&key);
        self.ids.insert(key.clone(), (now, id.clone()));
        self.pulls.insert(key, (now, pull));
        Some(id)
    }

    /// What GitHub knows the pull request `key` by now, asked in the directory `top`. What it told
    /// once, also to an earlier postman, may not be so any more: its answer is good for `fresh`.
    fn id_now(&mut self, top: &Path, key: Number, fresh: Duration) -> Option<String> {
        let told = { self.told(&key) }.filter(|(at, _)| at.elapsed() <= fresh);
        if let Some((_, id)) = told {
            return Some(id.clone());
        }
        let just_asked = |at: &Instant| !fresh.is_zero() && at.elapsed() < GITHUB_AGAIN;
        if self.silent.get(&key).is_some_and(just_asked) {
            return None;
        }
        self.ask_id(top, key)
    }

    /// Finds out which of the mailboxes of other addresses lead to other pull requests. Those that
    /// lead to the same one are a matter for the owner: each of them has only a part of the letters,
    /// so none of them tells who the author is or what came last.
    fn tell_apart(&mut self, case: &mut Case, fresh: Duration) -> Result<(), Wait> {
        let others: Vec<Mailbox> = { case.around.others.iter() }
            .filter(|(_, what)| !what.iter().all(|it| case.is_past(it)))
            .map(|(other, _)| other.clone())
            .collect();
        case.apart.clear();
        let mut same = BTreeSet::new();
        for (top, address) in others {
            let key = (address.clone(), case.found.name.pr);
            let mut id = self.id_now(&top, key.clone(), fresh);
            let is_same = id.as_ref() == Some(&case.pull);
            if is_same && !fresh.is_zero() && !case.progress.told.contains("addresses") {
                // The owner is about to be told: not of what was so a moment ago.
                id = self.id_now(&top, key, Duration::ZERO);
            }
            match id {
                Some(id) if id == case.pull => same.insert(address),
                Some(_) if !case.pull.is_empty() => case.apart.insert(address),
                // Nobody knows which pull request one of the two is about.
                _ => false,
            };
        }
        if same.is_empty() {
            return Ok(());
        }
        if !case.progress.told.contains("addresses") {
            // So it is with where the letter itself lies.
            let own = self.id_now(&case.project.top, number_of(case), Duration::ZERO);
            if own.ok_or(Wait::GitHub)? != case.pull {
                return Err(Wait::Changed);
            }
        }
        same.extend(case.project.standing.id().map(str::to_string));
        Err(Wait::Addresses(same.into_iter().collect()))
    }

    /// What is there, is not known, and may tell that the letter is not the last one; or with
    /// `of_author` who the author is now.
    fn doubt(&self, case: &Case, of_author: bool) -> Option<Wait> {
        let found = case.found;
        let of_author_all = self.of_author(case);
        let last = of_author_all.iter().map(Signed::rank).max();
        let matters = |other: Rank| {
            let (round, kind, ..) = other;
            if of_author {
                kind != Kind::Review && last.is_none_or(|last| other >= last)
            } else {
                // Of one round and kind it may be either.
                (round, kind) >= (found.name.round, found.name.kind)
            }
        };
        let own = case.letters.iter().filter(|other| {
            other.name.pr == found.name.pr
                && other.path != found.path
                && matters(other.rank())
                && !case.is_past(&known_as(&other.path, &other.sha256))
        });
        let mut own = own.filter_map(|other| {
            match (&other.letter, self.dropped(case.project, other, &case.pull)) {
                (_, Some(Dropped::Here)) => None,
                // What the owner wants here they have not told.
                (_, Some(Dropped::Elsewhere)) => Some(Wait::Newer(other.path.clone())),
                (Err(why), None) if of_author || other.is_unread() => {
                    Some(Wait::Unread(other.path.clone(), why.to_string()))
                }
                _ => None,
            }
        });
        if let Some(wait) = own.next() {
            return Some(wait);
        }
        let gone = { self.gone(case).into_iter() }.filter(|it| !it.is_past);
        let mut gone = gone.filter_map(|it| match of_author {
            // An earlier postman did not keep in the log who had signed a letter.
            true if matters(it.rank()) && it.is_sure => it.from.is_empty().then(|| {
                let why = tr!("its file is gone", "файла больше нет", "файлу більше немає");
                Wait::Unread(it.path, why)
            }),
            true => matters(it.rank()).then_some(Wait::Newer(it.path)),
            false if it.rank() <= found.rank() => None,
            // GitHub has just told that it went out after all.
            false if it.is_sure => Some(Wait::Changed),
            false => Some(Wait::Newer(it.path)),
        });
        if let Some(wait) = gone.next() {
            return Some(wait);
        }
        let mut beside = case.beside().filter_map(|((path, sha256), letter)| {
            let (name, written) = letter?;
            let is_past = || case.is_past(&known_as(path, sha256));
            let matters = matters(letter::rank(name, written, path));
            (matters && !is_past()).then(|| Wait::Newer(path.clone()))
        });
        beside.next().or_else(|| case.shut(false))
    }

    /// The letters of the pull request that went out, or that the owner has sent, and of which the log
    /// alone tells: their files are gone, or about another pull request now. One that was written
    /// anew, or moved, is not. Whether one went out that was only about to, the comments tell.
    fn gone(&self, case: &Case) -> Vec<Signed> {
        let is_there = |name: Name, sha256: &str, gist: &str| {
            let pull = case.now.as_ref();
            pull.map_or(Some(false), |pull| is_on(pull, name, sha256, gist))
        };
        let is_apart = |entry: &Entry| is_apart(case, entry);
        let out = self.ledger.out(case.key(case.found), is_there, is_apart);
        { out.into_iter() }
            .filter(|known| {
                let (file, sha256) = (Path::new(&known.entry.letter), &known.entry.sha256);
                let is_it = |it: &Found| {
                    it.name.pr == known.name.pr
                        && (it.sha256 == *sha256 || it.path.file_name() == file.file_name())
                };
                !case.letters.iter().any(is_it)
            })
            .map(|known| {
                let (path, sha256) = (PathBuf::from(&known.entry.letter), &known.entry.sha256);
                Signed {
                    name: known.name,
                    written: UNIX_EPOCH + Duration::from_nanos(known.entry.written.unsigned_abs()),
                    from: known.entry.from.clone(),
                    is_past: !known.is_since || case.is_past(&known_as(&path, sha256)),
                    is_sure: known.is_sure,
                    path,
                }
            })
            .collect()
    }

    /// Whether something may be left to be done with the file, before its pull request is known.
    /// One that was written before the first start is left alone, unless the log knows its text.
    fn may_be_due(&self, found: &Found, since: SystemTime) -> bool {
        let progress = self.ledger.progress(by_file(found));
        is_settled(found)
            && !self.is_done(found)
            && (progress.closed.is_none() || progress.moved)
            && (found.written >= since || self.ledger.knows(&found.sha256))
    }

    /// Whether it is known that nothing is left to be done with the file.
    fn is_done(&self, found: &Found) -> bool {
        self.done.get(&file(found)) == Some(&self.ledger.told(&found.sha256))
    }

    /// Notes that nothing is left to be done with the file, until the log tells something new.
    fn set_done(&mut self, found: &Found) {
        let told = self.ledger.told(&found.sha256);
        self.done.insert(file(found), told);
    }

    /// Notes of all files with the letter that nothing is left to be done.
    fn all_done(&mut self, case: &Case) {
        // Once its pull request is known it may turn out to be another letter than the one whose
        // file is gone.
        if case.progress.moved && case.pull.is_empty() {
            return;
        }
        // Not noted, not done: the next look does it. So it does, too, when the address has begun
        // to lead to another pull request: what became of the letter was about the other one.
        let noted = self.note_later_copies(case);
        if noted.is_err() || self.pull_id(case.project, case.found.name.pr) != case.pull {
            return;
        }
        for copy in case.copies() {
            if !self.may_be_another(case, copy) {
                self.set_done(copy);
            }
        }
    }

    /// Whether the log has the letter in the file `found`, one of the project of the case, by the
    /// address alone, and GitHub does not tell now where that leads: it may be one of another pull
    /// request that is the same.
    fn may_be_another(&self, case: &Case, found: &Found) -> bool {
        case.is_untold()
            && self.ledger.knows(&found.sha256)
            && self.ledger.progress(by_file(found)).closed.is_none()
    }

    /// The files in all mailboxes that hold the same as the letter. One about another pull request is a
    /// letter of its own.
    fn twins<'a>(&self, case: &Case<'a>) -> Vec<Twin<'a>> {
        let found = case.found;
        let mut twins = Vec::new();
        for (project, letters) in case.projects {
            let same: Vec<&Found> = { letters.iter() }
                .filter(|it| it.sha256 == found.sha256 && it.name.pr == found.name.pr)
                .collect();
            if same.is_empty() {
                continue;
            }
            let pull = match &project.standing {
                Standing::At(address) => { self.told(&(address.clone(), found.name.pr)) }
                    .filter(|(at, _)| at.elapsed() <= PULL_FRESH)
                    .map_or("", |(_, id)| id),
                _ => "",
            };
            let is_own = project.boxes == case.project.boxes;
            let is_copy = is_own && case.pull.is_empty()
                || matches!(project.standing, Standing::Nowhere(_))
                || !pull.is_empty() && pull == case.pull;
            // While nobody knows which pull request the other one is about, it may be a copy.
            if is_copy || pull.is_empty() && case.project.may_be(project) {
                let at = match &project.standing {
                    Standing::At(address) => Some(address.as_str()),
                    _ => None,
                };
                twins.extend({ same.into_iter() }.map(|found| Twin { found, is_copy, at }));
            }
        }
        twins
    }

    /// Asks GitHub which pull requests those files are about that hold the same as the letter and
    /// are new to the log: now, since what it told before they came says nothing of them. Of those
    /// where the letter lies, and of its own file, only `with_own`. It may take its time, so this
    /// is not done between a check and what it is for.
    fn ask_of_copies(&mut self, case: &Case, with_own: bool) {
        let found = case.found;
        for (project, letters) in case.projects {
            let is_news = |it: &Found| {
                it.sha256 == found.sha256
                    && it.name.pr == found.name.pr
                    && !self.ledger.knows_file(it)
            };
            if let Standing::At(address) = &project.standing
                && (with_own || project.boxes != case.project.boxes)
                && letters.iter().any(is_news)
            {
                let key = (address.clone(), found.name.pr);
                self.id_now(&project.top, key, Duration::ZERO);
            }
        }
    }

    /// Notes which files are copies of the letter, before anything is done with it: they stay copies
    /// when the addresses of their working copies change.
    fn note_copies(&mut self, case: &Case) -> io::Result<()> {
        let found = case.found;
        let first = self.ledger.first_file(case.key(found));
        let first = first.unwrap_or_else(|| found.path.clone());
        for Twin { found, is_copy, at } in self.twins(case) {
            if found.path == first || self.ledger.knows_file(found) {
                continue;
            }
            let of = if is_copy { &first } else { Path::new("") };
            let mut seen = entry(case, found, Step::Seen, &of.to_string_lossy());
            if let Some(at) = at.filter(|_| !is_copy) {
                // While its mailbox has this address, GitHub will tell which one it is about.
                seen.project = at.to_string();
                seen.pull.clear();
            }
            self.add(seen, found)?;
        }
        Ok(())
    }

    /// The same for those that have come since something was done with the letter. Returns whether that
    /// could be done: while nobody knows which pull request the letter is about, none is known to be
    /// its copy.
    fn note_later_copies(&mut self, case: &Case) -> io::Result<bool> {
        if !self.ledger.has_history(case.key(case.found)) {
            return Ok(true);
        }
        self.ask_of_copies(case, true);
        if case.is_untold() {
            return Ok(false);
        }
        self.note_copies(case).map(|()| true)
    }

    /// Whether it is time to do something with the letter. One from before the first start is
    /// left alone, unless the owner has sent it.
    fn is_due(&self, case: &Case, since: SystemTime) -> bool {
        (case.progress.closed.is_none() || self.may_be_another(case, case.found))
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
        let read = read.and_then(|()| self.note_later_copies(case).map(|_| ()));
        let wrong = read.err().map(|err| err.to_string());
        if let Some(wrong) = wrong.or_else(|| self.unsettled.clone()) {
            return Some(case.waiting(&Wait::Log(wrong), first));
        }
        let paused = self.state.paused();
        let file = file(case.found);
        match (self.retry.get(&file), before) {
            (Some(at), Some(item)) if !paused && Instant::now() < *at => return Some(item.clone()),
            _ => {}
        }
        // GitHub may have taken its time with the letters before this one.
        self.places.forget();
        case.around = self.around(case.projects, case.project, case.found.name.pr);
        let wait = if paused {
            Wait::Paused
        } else {
            let taken = match self.recover(case) {
                Ok(false) => match case.unknown_pull() {
                    Some(unknown) => Err((unknown, false)),
                    None => match self.writer_is_done(case) {
                        Err(wait) => Err((wait, false)),
                        Ok(()) => self.carry(case).map_err(|wait| (wait, true)),
                    },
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
            let is_told = case.progress.told.contains(about);
            let may_tell = if is_told {
                Ok(())
            } else {
                let still = self.is_still(case);
                still.and_then(|()| self.go_on_at_once(case))
            };
            // Not logged, not told: the next look tells it.
            let told = may_tell.and_then(|()| self.tell_owner(case, about, &text));
            if told.is_ok() && matches!(wait, Wait::Versions(_)) {
                // One question about all versions of a letter.
                for other in self.open_versions(case) {
                    if !self.ledger.progress(case.key(other)).told.contains(about) {
                        let _ = self.note(case, other, Step::Told, about);
                    }
                }
            }
        }
        Some(case.waiting(&wait, first))
    }

    /// Delivers one letter as the owner asks, to the session the owner names, if any: also
    /// while paused, after the last round, and when it has ended without the author. Nothing
    /// is typed into a pane that is busy or in focus all the same; the letter then waits with
    /// the others. Returns why it was not delivered.
    pub fn send(&mut self, path: &Path, session: Option<&str>) -> Result<(), String> {
        self.with(path, |postman, case| {
            if case.progress.woken {
                return Err(Halt::Ends(tr!(
                    "this letter has been delivered already",
                    "это письмо уже доставлено",
                    "цей лист уже доставлено"
                )));
            }
            case.by_hand = true;
            if postman.recover(case)? {
                return Err(Halt::Ends(case.told.clone()));
            }
            let session = match session {
                Some(wanted) => { case.records.rows.iter() }
                    .map(|row| (&row.sid, &row.session))
                    .find(|(sid, session)| *sid == wanted || session.session_id == wanted)
                    .filter(|(_, session)| !session.ended)
                    .map(|(_, session)| session.session_id.clone())
                    .ok_or_else(|| {
                        Halt::Ends(tr!(
                            "no open session {wanted}: see disp ls",
                            "нет открытой сессии {wanted}: смотри disp ls",
                            "немає відкритої сесії {wanted}: дивись disp ls"
                        ))
                    })?,
                None => String::new(),
            };
            // What lies in a mailbox of another pull request is told apart first, whatever the
            // owner has decided past before.
            case.progress.past.clear();
            let _ = postman.tell_apart(case, PULL_FRESH);
            let asked = postman.log(case, Step::Asked, &session);
            // The log has more now, and what is around the letter is judged by it.
            case.around = postman.around(case.projects, case.project, case.found.name.pr);
            asked.and_then(|()| postman.carry(case))?;
            if case.progress.woken {
                Ok(())
            } else {
                Err(Halt::Ends(case.told.clone()))
            }
        })
    }

    /// Leaves one letter alone from now on.
    pub fn drop(&mut self, path: &Path) -> Result<(), String> {
        self.with(path, |postman, case| {
            // When GitHub does not tell which pull request it is about, the log tells the file.
            postman.log(case, Step::Closed, DROPPED)?;
            if matches!(case.unknown_pull(), Some(Wait::GitHub | Wait::Repository(_))) {
                postman.outside.tell(&tr!(
                    "nobody knows now which pull request this letter is about: an earlier one may wait until you drop this one again, or send that one",
                    "сейчас неизвестно, из какого PR это письмо: более раннее может ждать, пока ты не отменишь это ещё раз или не отправишь то",
                    "зараз невідомо, з якого PR цей лист: раніший може чекати, доки ти не скасуєш цей ще раз або не надішлеш той"
                ));
            }
            Ok(())
        })
    }

    /// Runs `action` on the letter in the file `path`. If it waits after that, it is in the queue
    /// before the command ends: what has led to it may be gone at the next look.
    fn with(
        &mut self,
        path: &Path,
        action: impl FnOnce(&mut Carrier, &mut Case<'_>) -> Result<(), Halt>,
    ) -> Result<(), String> {
        let _turn = self.state.turn()?;
        self.begin()?;
        if let Some(wrong) = self.unsettled.take() {
            return Err(Wait::Log(wrong).why());
        }
        self.places.forget();
        let boxes = self.boxes(&Board::load().rows());
        let letters = self.letters(&boxes);
        let projects = self.projects(boxes, letters);
        for (project, letters) in &projects {
            if let Some(found) = letters.iter().find(|found| found.path == path) {
                self.identify(project, found.name.pr);
            }
        }
        let records = Records::now();
        let projects = self.in_order(projects);
        for (at, (project, letters)) in projects.iter().enumerate() {
            let Some(found) = letters.iter().find(|found| found.path == path) else {
                continue;
            };
            let mut case = self.case(&projects, at, found, &records);
            case.around = self.around(&projects, project, found.name.pr);
            self.look_up(&mut case).map_err(|err| err.to_string())?;
            self.ask_of_copies(&case, false);
            let done = action(self, &mut case);
            let is_it = |item: &Waiting| {
                item.sha256 == found.sha256 && case.copies().any(|copy| copy.path == item.letter)
            };
            let known = self.waiting.iter().find(|item| is_it(item));
            let since = known.map_or_else(config::now, |item| item.since);
            let waits = match &done {
                _ if case.progress.closed.is_some() => Some(None),
                Err(Halt::Waits(wait)) => Some(Some(case.waiting(wait, since))),
                _ => None,
            };
            if let Some(item) = waits {
                let mut queue = self.waiting.clone();
                queue.retain(|item| !is_it(item));
                queue.extend(item);
                let kept = self.state.set_queue(&queue);
                kept.map_err(|err| err.to_string())?;
            }
            return done.map_err(|halt| match halt {
                Halt::Waits(wait) => wait.why(),
                Halt::Ends(why) => why,
            });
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
        self.dropped(case.project, found, &case.pull).is_some()
    }

    /// Where the owner has told that they do not want the letter, in a mailbox of `project`, carried:
    /// at the pull request `pull`, or at another one, where its address led then. Of a mailbox that
    /// has no address nobody can tell more than that it was this file.
    fn dropped(&self, project: &Project, found: &Found, pull: &str) -> Option<Dropped> {
        let progress = self.ledger.progress(Key {
            found,
            project: project.standing.id().unwrap_or_default(),
            pull,
        });
        let is_at = matches!(project.standing, Standing::At(_));
        let is_elsewhere = progress.closed_elsewhere || progress.closed_untold && is_at;
        match progress.closed.as_deref() {
            Some(DROPPED | NOT_CHOSEN) if is_elsewhere => Some(Dropped::Elsewhere),
            Some(DROPPED | NOT_CHOSEN) => Some(Dropped::Here),
            _ => None,
        }
    }

    /// Whether `other` has come after the letter. One of a later round or kind has, also when its
    /// header is not in order, or not there yet: it has a name, and what it says is not known.
    fn is_overtaken_by(&self, case: &Case, other: &Found) -> bool {
        let found = case.found;
        other.name.pr == found.name.pr
            && match other.name.order(&found.name) {
                Ordering::Greater => !self.is_set_aside(case, other),
                Ordering::Equal => other.rank() > found.rank() && self.counts(case, other),
                Ordering::Less => false,
            }
    }

    /// Whether the writer of the letter is done with it: a letter is the last thing an agent
    /// writes in a turn, and that turn must be over. Every session of that agent that was in a
    /// turn when the letter was written may be the writer, so all of them must have ended it,
    /// wherever they work, but for those in another repository. A session whose turn began
    /// later is at work on something else.
    fn writer_is_done(&self, case: &Case) -> Result<(), Wait> {
        let journal = case.records.journal()?;
        let written = unix(case.found.written);
        let letter = case.found.letter.as_ref().ok();
        let writer = letter.and_then(|letter| self.config.agent(&letter.from));
        let is_at_work = case.records.rows.iter().any(|row| {
            let session = &row.session;
            matches!(session.status, Status::Working | Status::Waiting)
                && !session.ended
                && row.view != View::Lost
                && writer.is_none_or(|writer| session.agent == writer)
                && case.project.place(session) != Place::Elsewhere
                && (session.turn_started.is_none_or(|began| began <= written)
                    || works_since(journal, session, written))
        });
        if is_at_work {
            return Err(Wait::Writing);
        }
        Ok(())
    }

    /// Takes all the steps of the letter that can be taken.
    fn carry(&mut self, case: &mut Case) -> Result<(), Wait> {
        let found = case.found;
        let asked = case.progress.asked.is_some();
        if let Some(unknown) = case.unknown_pull() {
            return Err(unknown);
        }
        if case.shut(false).is_some() {
            // It may be about another pull request.
            self.tell_apart(case, PULL_FRESH)?;
        }
        if let Some(shut) = case.shut(false) {
            return Err(shut);
        }
        // Both were sent for this pull request, whatever GitHub tells now.
        let is_apart = |entry: &Entry| is_apart(case, entry);
        let later = self.ledger.overruled(case.key(found), is_apart);
        let unsure = later.unsure.map(|entry| PathBuf::from(&entry.letter));
        if let Some(how) = later.ends {
            return self.end_for_another(case, how);
        }
        if let Some(letter) = unsure {
            return Err(Wait::Newer(letter));
        }
        if let Err(Wrong::Unread(why)) = &found.letter {
            return Err(Wait::Unread(found.path.clone(), why.clone()));
        }
        // While the letter waited, its address may have begun to lead elsewhere, or back.
        let id = self.id_now(&case.project.top, number_of(case), PULL_FRESH);
        if id.is_some_and(|id| id != case.pull) {
            return Err(Wait::Changed);
        }
        // It is the same letter by the name of its file and its pull request, in whatever folder
        // or clone: what went out, or was dropped, may have been a copy.
        let went_out = !asked && self.ledger.went_out_changed(case.key(found));
        if went_out {
            // What became of another letter ends this one.
            self.confirm(case)?;
        }
        // The owner was asked to choose between this version and others, and has sent another.
        if went_out
            && case.progress.told.contains("versions")
            && self.ledger.was_another_asked(case.key(found))
        {
            return self.end(case, NOT_CHOSEN);
        }
        if !went_out {
            self.tell_apart(case, PULL_FRESH)?;
        }
        if !asked && !went_out && case.progress.elsewhere {
            return Err(Wait::Elsewhere);
        }
        if !went_out && !case.progress.posted {
            let mut others = self.open_versions(case);
            others.retain(|other| !case.is_past(&known_as(&other.path, &other.sha256)));
            if let Some((other, Err(why))) = { others.iter() }
                .map(|other| (other, &other.letter))
                .find(|(other, _)| other.is_unread())
            {
                return Err(Wait::Unread(other.path.clone(), why.to_string()));
            }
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
                self.confirm(case)?;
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
        let overtaken = { case.letters.iter() }
            .filter(|other| !case.is_past(&known_as(&other.path, &other.sha256)))
            .any(|other| self.is_overtaken_by(case, other));
        if !self.ledger.attempts(case.key(found)).is_empty() {
            // Whether GitHub has taken what it did not confirm, it tells now.
            self.confirm(case)?;
        }
        let is_later = |it: &Signed| it.is_sure && !it.is_past && it.rank() > found.rank();
        if overtaken || self.gone(case).iter().any(is_later) {
            self.confirm(case)?;
            return self.end_for_another(case, OVERTAKEN);
        }
        if let Some(doubt) = self.doubt(case, false) {
            return Err(doubt);
        }
        if letter.name.kind == Kind::Review {
            self.copy(case)?;
        }
        self.route(case, letter, &pull)
    }

    /// What GitHub tells of the pull request now, and of those the copies of the letter are about.
    fn ask(&mut self, case: &mut Case) -> Result<Pull, Wait> {
        self.ask_of_copies(case, false);
        let number = number_of(case);
        let told = self.ask_id(&case.project.top, number.clone());
        let pull = { told.and_then(|_| self.pulls.get(&number)) }
            .map(|(_, pull)| pull.clone())
            .ok_or(Wait::GitHub)?;
        // Another one is there now: the address leads to another repository since.
        if pull.id != case.pull {
            return Err(Wait::Changed);
        }
        case.now = Some(pull.clone());
        Ok(pull)
    }

    /// The same, asked once at each look. What GitHub told at an earlier one ends no letter: the
    /// address may lead elsewhere since, or the pull request be closed.
    fn confirm(&mut self, case: &mut Case) -> Result<Pull, Wait> {
        match &case.now {
            Some(pull) => Ok(pull.clone()),
            None => self.ask(case),
        }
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
        let before = self.ledger.unconfirmed(key);
        let is_there = |it: &String| is_on(&pull, letter.name, it, self.ledger.gist(it));
        let known = before.iter().find(|it| is_there(it) == Some(true));
        let may_be_there = before.iter().any(|it| is_there(it).is_none());
        if let Some(sha256) = known.cloned() {
            let entry = Entry {
                sha256,
                ..entry(case, case.found, Step::Posted, "found")
            };
            let added = self.add(entry, case.found);
            return added.map_or_else(
                |err| Err(Wait::Log(err.to_string())),
                |()| Err(Wait::Changed),
            );
        }
        if may_be_there && case.progress.asked.is_none() {
            return Err(Wait::Versions(case.found.path.display().to_string()));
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
        // An earlier postman did not keep what the letter says.
        if !case.progress.posting || self.ledger.gist(sha256).is_empty() {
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
        let old = match fs::read(&to) {
            Ok(old) => Some(old),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            // It may be a newer one.
            Err(err) => return Err(failed(&err)),
        };
        if let Some(old) = old {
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

    /// Brings the letter to whoever it is for. The owner who asked for it has decided; else the
    /// author answers `changes` and merges after `ready`, and everything else is the owner's.
    fn route(&mut self, case: &mut Case, letter: &Letter, pull: &Pull) -> Result<(), Wait> {
        let from = &letter.from;
        let last_round = letter.name.round >= self.config.rounds;
        let is_response = letter.name.kind == Kind::Response;
        let for_owner = match letter.verdict {
            None if is_response && last_round => {
                let text = tr!(
                    "answers the last review round: you decide",
                    "отвечает на последний раунд ревью: решаешь ты",
                    "відповідає на останній раунд рев'ю: вирішуєш ти"
                );
                Some(("rounds", text))
            }
            None => {
                let reviewer = { self.config.agent(from) }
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
                Some(("review", text))
            }
            Some(_) if case.progress.asked.is_some() => None,
            Some(Verdict::Stop) => {
                let text = tr!(
                    "is for you to decide",
                    "ждёт твоего решения",
                    "чекає на твоє рішення"
                );
                Some(("stop", text))
            }
            Some(Verdict::Changes) if last_round => {
                let rounds = self.config.rounds;
                let text = tr!(
                    "comes after {rounds} rounds: you decide",
                    "пришло после {rounds} раундов: решаешь ты",
                    "надійшло після {rounds} раундів: вирішуєш ти"
                );
                Some(("rounds", text))
            }
            Some(Verdict::Changes | Verdict::Ready) => None,
        };
        // Before the typing GitHub is asked anyway, once there is somebody to type to.
        if for_owner.is_none() && pull.is_open() {
            return self.wake(case, letter, pull);
        }
        let pull = self.confirm(case)?;
        match for_owner {
            _ if !pull.is_open() => self.close(case, letter),
            Some((about, text)) => self.hand_over(case, about, &text),
            None => self.wake(case, letter, &pull),
        }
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
            return self.end(case, "pull request closed");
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
        self.tell_apart(case, Duration::ZERO)?;
        // The letter may have waited for hours, and the pull request been merged meanwhile.
        let now = self.ask(case)?;
        if !now.is_open() {
            return self.close(case, letter);
        }
        // Nothing found out before that answer counts after it.
        self.go_on(case)?;
        let author = match self.reader(case, letter, &now)? {
            Ok(author) => author,
            Err((about, text)) => return self.hand_over(case, about, &text),
        };
        // Git took its time as well.
        self.no_old_programs(case)?;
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
            let entry = Entry {
                n: self.ledger.next(),
                ..entry(case, case.found, Step::Woken, &session)
            };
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
        let doubt = self.doubt(case, false).or_else(|| self.doubt(case, true));
        doubt.map_or(Ok(()), Err)?;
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
    /// it may be in the prompt, sent or not. The log tells which letter it was, wherever its
    /// repository leads now.
    fn recover(&mut self, case: &mut Case) -> Result<bool, Wait> {
        if !case.progress.typing || case.progress.woken {
            return Ok(false);
        }
        self.unconfirmed(case, "")?;
        Ok(true)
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
            return Ok({ case.records.rows.iter() }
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
        let journal = case.records.journal()?;
        let reviewer = self.config.agent(&letter.from);
        // Two with nothing to tell which one is later, signed by two agents, tell of neither.
        let letters = self.of_author(case);
        let config = &self.config;
        let last = { letters.iter().max_by(|a, b| a.rank().cmp(&b.rank())) }.filter(|last| {
            { letters.iter() }
                .filter(|other| other.rank() == last.rank())
                .all(|other| config.agent(&other.from) == config.agent(&last.from))
        });
        let author = last.and_then(|last| config.agent(&last.from));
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
        let rows = &case.records.rows;
        let ours: Vec<&Row> = { rows.iter() }
            .filter(|row| {
                let agent = row.session.agent.as_str();
                reviewer != Some(agent)
                    && author.is_none_or(|author| author == agent)
                    && case.project.place(&row.session) != Place::Elsewhere
            })
            .collect();
        let mut writers: Vec<&Row> = match (last, author) {
            (Some(last), Some(_)) => ours
                .iter()
                .filter(|row| in_a_turn(journal, &row.session, unix(last.written)))
                .map(|row| goes_on_in(row, rows))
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

    /// The requests and responses of the pull request that count, and of which it is known who has
    /// signed them.
    fn of_author(&self, case: &Case) -> Vec<Signed> {
        let files = { case.letters.iter() }
            .filter(|other| other.name.pr == case.found.name.pr && self.counts(case, other))
            .filter_map(|other| {
                Some(Signed {
                    name: other.name,
                    path: other.path.clone(),
                    written: other.written,
                    from: other.letter.as_ref().ok()?.from.clone(),
                    is_past: false,
                    is_sure: true,
                })
            });
        { files.chain(self.gone(case)) }
            .filter(|it| it.name.kind != Kind::Review && !it.from.is_empty())
            .filter(|it| it.is_sure)
            .collect()
    }

    /// The letter goes to the owner, and is done.
    fn hand_over(&mut self, case: &mut Case, about: &str, text: &str) -> Result<(), Wait> {
        self.go_on(case)?;
        self.tell_owner(case, about, text)?;
        self.log(case, Step::Closed, about)
    }

    /// Ends the letter for what became of another one, given that all is read that may tell of that.
    fn end_for_another(&mut self, case: &mut Case, how: &str) -> Result<(), Wait> {
        if case.shut(true).is_some() {
            // What they have decided past was not told apart for that.
            let others: Vec<Mailbox> = case.around.others.keys().cloned().collect();
            for (top, address) in others {
                let key = (address.clone(), case.found.name.pr);
                let id = self.id_now(&top, key, PULL_FRESH);
                if id.is_some_and(|id| id != case.pull) {
                    case.apart.insert(address);
                }
            }
        }
        match case.shut(true) {
            Some(shut) => Err(shut),
            None => self.end(case, how),
        }
    }

    /// The letter ends. What that was found out from may have changed while GitHub was asked.
    fn end(&mut self, case: &mut Case, how: &str) -> Result<(), Wait> {
        self.go_on(case)?;
        self.log(case, Step::Closed, how)
    }

    /// Notifies the owner of something about the letter, once, given that this may be done now. An
    /// owner who sent it by hand reads it at the terminal.
    fn tell_owner(&mut self, case: &mut Case, about: &str, text: &str) -> Result<(), Wait> {
        case.told = text.to_string();
        if case.progress.told.contains(about) {
            return Ok(());
        }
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

    /// Adds a step to the delivery log, after the copies of the letter: these are known before
    /// anything is done with it.
    fn log(&mut self, case: &mut Case, step: Step, detail: &str) -> Result<(), Wait> {
        let copies = match step {
            Step::Telling | Step::Told => Ok(()),
            _ => self.note_copies(case),
        };
        let added = copies.and_then(|()| self.note(case, case.found, step, detail));
        case.progress = self.ledger.progress(case.key(case.found));
        added.map_err(|err| Wait::Log(err.to_string()))
    }

    /// Adds a step of `found`, a letter of the same pull request, to the delivery log. A dry run
    /// leaves the task folders alone.
    fn note(&mut self, case: &Case, found: &Found, step: Step, detail: &str) -> io::Result<()> {
        self.add(entry(case, found, step, detail), found)
    }

    /// Adds the line `entry` about `found` to the delivery log.
    fn add(&mut self, entry: Entry, found: &Found) -> io::Result<()> {
        let folder = (!self.state.dry).then(|| folder(found));
        self.ledger.append(entry, folder)
    }

    /// Whether the next step may be taken, asked right before each. GitHub takes its time, and what
    /// was read before it answered may not be so any more: a letter that has been written anew, or
    /// got company in whatever mailbox, or whose repository leads elsewhere, is looked at anew, and
    /// so is whether its writer is done. The pause holds from the moment it is asked for, also in the
    /// middle of a letter.
    fn go_on(&mut self, case: &mut Case) -> Result<(), Wait> {
        self.is_still(case)?;
        if !case.by_hand {
            self.writer_is_done(case)?;
        }
        self.go_on_at_once(case)
    }

    /// Whether all the letter is judged by is as it was. The sessions are read again.
    fn is_still(&mut self, case: &mut Case) -> Result<(), Wait> {
        if self.around_now(case).as_ref() != Some(&case.around) {
            return Err(Wait::Changed);
        }
        case.records = Records::now();
        Ok(())
    }

    /// The same without asking any other program, after [`Carrier::is_still`] and what little had to
    /// be asked since.
    fn go_on_at_once(&mut self, case: &Case) -> Result<(), Wait> {
        let (_, letters) = self.boxes_with(case.found.name.pr);
        let is_read = self.glance(&letters) == case.read
            && self.ledger.read_beside() == case.around.logs
            && self.ledger.is_as_left()
            && Records::now().agree_with(&case.records);
        if !is_read {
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
        written: nanos(found.written),
        from: { found.letter.as_ref() }.map_or_else(|_| String::new(), |it| it.from.clone()),
        gist: match (step, &found.letter) {
            (Step::Posting, Ok(letter)) => letter.gist(),
            _ => String::new(),
        },
        step,
        detail: detail.to_string(),
        past: match step {
            Step::Asked => case.past(),
            _ => Vec::new(),
        },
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
    { case.records.rows.iter() }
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

/// The letter as it is looked up in the log before anybody knows its pull request: only the file, and
/// the working copy it is in, tell then.
fn by_file(found: &Found) -> Key<'_> {
    Key {
        found,
        project: "",
        pull: "",
    }
}

/// Whether the letter with the name `name`, the digest `sha256` and the gist `gist` is among the comments
/// on the pull request. `None`: one of them may be it ([`letter::is_comment_of`]).
fn is_on(pull: &Pull, name: Name, sha256: &str, gist: &str) -> Option<bool> {
    let comments = pull.comments();
    let known: Vec<Option<bool>> = comments
        .map(|comment| letter::is_comment_of(comment, name, sha256, gist))
        .collect();
    match known.contains(&Some(true)) {
        false if known.contains(&None) => None,
        is_it => Some(is_it),
    }
}

/// Whether the line `entry` was written about a letter in another repository than that of the case.
/// Its address tells which one it was, or the place of the file when it had none. While there is no
/// such mailbox any more nobody knows.
fn is_apart(case: &Case, entry: &Entry) -> bool {
    let file = Path::new(&entry.letter);
    let mut projects = case.projects.iter().map(|(project, _)| project);
    let there = projects.find(|project| match entry.project.as_str() {
        "" => project.boxes.iter().any(|top| file.starts_with(top)),
        address => project.standing.id() == Some(address),
    });
    there.is_some_and(|there| !case.project.may_be(there))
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

/// The same, and when it was written.
fn dated(found: &Found) -> (File, SystemTime) {
    (file(found), found.written)
}

/// Why nobody knows what the letter at `path` says that the look has not come across. `None`: it is
/// gone, or no letter of its own any more.
fn why_unseen(path: &Path) -> Option<String> {
    let is_behind_link = path.is_symlink() || path.parent().is_some_and(Path::is_symlink);
    match fs::symlink_metadata(path) {
        Err(err) if is_gone(&err) => None,
        Err(err) => Some(err.to_string()),
        // It was not there a moment ago.
        Ok(meta) if meta.is_file() && !is_behind_link => Some("it is written anew".to_string()),
        Ok(_) => None,
    }
}

/// Whether there is nothing in the place of what could not be read.
fn is_gone(err: &io::Error) -> bool {
    use io::ErrorKind::{NotADirectory, NotFound};
    matches!(err.kind(), NotFound | NotADirectory)
}

/// Whether the file has been left alone for long enough to be read.
fn is_settled(found: &Found) -> bool {
    found.written + SETTLED <= moment(config::now())
}

/// The task folder of a letter.
fn folder(found: &Found) -> &Path {
    found.path.parent().unwrap_or(Path::new("."))
}

/// The letter of the project named `project` as it stands in the queue.
fn waiting(found: &Found, project: &str, wait: &Wait, since: i64) -> Waiting {
    Waiting {
        letter: found.path.clone(),
        sha256: found.sha256.clone(),
        project: project.to_string(),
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

/// The moment in nanoseconds of unix time.
fn nanos(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |at| i64::try_from(at.as_nanos()).unwrap_or(i64::MAX))
}

/// The moment `at`, in unix seconds.
fn moment(at: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(u64::try_from(at).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file of a letter may be away for a moment, just when the postman looks.
    #[test]
    fn a_letter_the_look_has_missed_is_not_gone() {
        let dir = std::env::temp_dir().join(format!("postman-missed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("task/a-folder")).expect("a task folder");
        std::os::unix::fs::symlink(dir.join("task"), dir.join("linked")).expect("a link");
        let letter = dir.join("task/letter");
        assert_eq!(why_unseen(&letter), None);
        fs::write(&letter, "").expect("a letter");
        std::os::unix::fs::symlink(&letter, dir.join("task/link")).expect("a link");
        assert!(why_unseen(&letter).is_some());
        assert!(why_unseen(&letter.join("under")).is_none());
        for other in ["task/a-folder", "task/link", "linked/letter"] {
            assert_eq!(why_unseen(&dir.join(other)), None, "{other}");
        }
        fs::remove_dir_all(&dir).expect("clean up");
    }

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
