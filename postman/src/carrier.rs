//! What is done with a letter, and when.
//!
//! The postman does not follow events. At every look it compares the mailboxes with their
//! delivery logs and takes the next step of every letter that is not done yet. So it does
//! not matter which events it has seen, how often it looks, or whether it was running when
//! the letter came.
//!
//! The steps of a letter: it is posted to the pull request; a review is copied to
//! `_docs/___result_review.md`; then a review that asks for changes wakes the author, and
//! everything else goes to the owner. Each step is in the log before the next one is taken.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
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
use crate::ledger::{DROPPED, Entry, Ledger, Progress, Step};
use crate::letter::{self, Found, Kind, Letter, Name, Verdict};
use crate::outside::{Outside, Pull, Said};
use crate::project::{self, Project};
use crate::state::{State, Waiting};

/// How long a file must have been left alone before it is read as a letter.
const SETTLED: Duration = Duration::from_secs(5);

/// How soon a letter that waits for an agent is tried again.
const AGAIN: Duration = Duration::from_secs(5);

/// How soon a letter is tried again when GitHub did not answer.
const GITHUB_AGAIN: Duration = Duration::from_secs(60);

/// How long GitHub may be silent before the owner is told.
const GITHUB_SILENT: i64 = 600;

/// How long what GitHub told of a pull request is good for.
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
    /// The author's pane is in focus.
    Focused(String),
    /// The author is at work, or waits for the owner.
    Busy(String),
    /// The author's session has failed or hangs.
    Failed(String),
    /// There are several sessions the letter may be for.
    Several(String),
    /// Programs of disp run that may change a session unseen.
    Old(String),
}

impl Wait {
    /// The word for the queue.
    fn key(&self) -> &'static str {
        match self {
            Wait::Writing => "writing",
            Wait::Paused => "paused",
            Wait::GitHub => "github",
            Wait::Log(_) => "log",
            Wait::Focused(_) => "focus",
            Wait::Busy(_) => "busy",
            Wait::Failed(_) => "failed",
            Wait::Several(_) => "several",
            Wait::Old(_) => "old",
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
            Wait::Failed(why) => tr!(
                "the author's session needs you: {why}",
                "сессии автора нужен ты: {why}",
                "сесії автора потрібен ти: {why}"
            ),
            Wait::Several(sessions) => tr!(
                "several sessions may be the author's: {sessions}; choose with postman send <letter> <session>",
                "автором может быть несколько сессий: {sessions}; выбери: postman send <письмо> <сессия>",
                "автором може бути кілька сесій: {sessions}; вибери: postman send <лист> <сесія>"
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
            Wait::Writing | Wait::Paused => None,
            Wait::GitHub | Wait::Log(_) => (now - since >= GITHUB_SILENT).then_some("silent"),
            Wait::Focused(_) | Wait::Busy(_) => Some("waits"),
            Wait::Failed(_) => Some("failed"),
            Wait::Several(_) => Some("several"),
            // Told once for all letters.
            Wait::Old(_) => None,
        }
    }

    fn again(&self) -> Duration {
        match self {
            Wait::GitHub | Wait::Log(_) => GITHUB_AGAIN,
            _ => AGAIN,
        }
    }
}

/// A letter and all that is known about it while its steps are taken.
struct Case<'a> {
    project: &'a Project,
    /// All letters of the project.
    letters: &'a [Found],
    /// The sessions of disp.
    rows: &'a [Row],
    found: &'a Found,
    progress: Progress,
    /// The owner waits for the outcome at a terminal (`postman send`): nobody is notified,
    /// and the pause does not hold the letter back.
    by_hand: bool,
    /// What the owner was last told about the letter.
    told: String,
}

/// Carries letters.
pub struct Carrier {
    config: Config,
    state: State,
    outside: Outside,
    ledger: Ledger,
    pulls: HashMap<(PathBuf, u64), (Instant, Pull)>,
    retry: HashMap<String, Instant>,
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
            retry: HashMap::new(),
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
        let rows = Board::load().rows();
        let earlier = self.state.queue();
        let mut queue = Vec::new();
        // A letter copied to another folder or working copy is the same letter.
        let mut seen = HashSet::new();
        for project in project::known(&rows, &self.config) {
            let letters = letter::mailbox(&project.boxes);
            for found in &letters {
                if !seen.insert(found.sha256.clone()) {
                    continue;
                }
                let mut case = Case {
                    project: &project,
                    letters: &letters,
                    rows: &rows,
                    found,
                    progress: Progress::default(),
                    by_hand: false,
                    told: String::new(),
                };
                let before = earlier.iter().find(|item| item.sha256 == found.sha256);
                queue.extend(self.look_at(&mut case, since, before));
            }
        }
        self.state.set_queue(&queue).map_err(|err| err.to_string())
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
        let sha256 = case.found.sha256.clone();
        // Without the log nobody knows what has been done.
        if let Err(err) = self.look_up(case) {
            return Some(waiting(case, &Wait::Log(err.to_string()), first));
        }
        let untouched = case.progress == Progress::default();
        if case.progress.closed.is_some()
            || (untouched && case.found.written < since)
            || case.found.written + SETTLED > moment(now)
        {
            return None;
        }
        let wait = if !self.turn_is_over(case) {
            Wait::Writing
        } else if self.state.paused() {
            Wait::Paused
        } else {
            match (self.retry.get(&sha256), before) {
                (Some(at), Some(item)) if Instant::now() < *at => return Some(item.clone()),
                _ => {}
            }
            match self.carry(case) {
                Ok(()) => {
                    self.retry.remove(&sha256);
                    return None;
                }
                Err(wait) => {
                    self.retry.insert(sha256, Instant::now() + wait.again());
                    wait
                }
            }
        };
        if let Some(about) = wait.told_as(first, now) {
            let text = tr!("waits: {}", "ждёт: {}", "чекає: {}", wait.why());
            // Not logged, not told: the next look tells it.
            let _ = self.tell_owner(case, about, &text);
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
                .and_then(|()| postman.carry(case))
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
        let rows = Board::load().rows();
        for project in project::known(&rows, &self.config) {
            let letters = letter::mailbox(&project.boxes);
            let Some(found) = letters.iter().find(|found| found.path == path) else {
                continue;
            };
            let mut case = Case {
                project: &project,
                letters: &letters,
                rows: &rows,
                found,
                progress: Progress::default(),
                by_hand: false,
                told: String::new(),
            };
            self.look_up(&mut case).map_err(|err| err.to_string())?;
            let done = action(self, &mut case);
            if case.progress.closed.is_some() {
                let mut queue = self.state.queue();
                queue.retain(|item| item.sha256 != found.sha256);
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

    /// Looks up what has been done with the letter, in the logs of all folders it lies in.
    fn look_up(&mut self, case: &mut Case) -> io::Result<()> {
        let sha256 = &case.found.sha256;
        for copy in case.letters.iter().filter(|copy| copy.sha256 == *sha256) {
            self.ledger.include(folder(copy))?;
        }
        case.progress = self.ledger.progress(sha256);
        Ok(())
    }

    /// Whether the writer of the letter is done with it: a letter is the last thing an agent
    /// writes in a turn, and that turn must be over. It is, once a session of that agent has
    /// ended a turn the letter was written in, or when none is in such a turn. A session
    /// whose turn began after the letter was written is at work on something else.
    fn turn_is_over(&self, case: &Case) -> bool {
        let written = unix(case.found.written);
        let writer = case
            .found
            .letter
            .as_ref()
            .ok()
            .and_then(|letter| self.config.agent(&letter.from));
        let mut at_work = false;
        for row in case.rows {
            let session = &row.session;
            let other = writer.is_some_and(|writer| session.agent != writer);
            let later = session.turn_started.is_some_and(|began| began > written);
            if other || later || !case.project.has(session) {
                continue;
            }
            match session.status {
                _ if session.ended || row.view == View::Lost => {}
                Status::Working | Status::Waiting => at_work = true,
                _ if writer.is_some() && session.done_at.is_some_and(|at| at >= written) => {
                    return true;
                }
                _ => {}
            }
        }
        !at_work
    }

    /// Takes all the steps of the letter that can be taken.
    fn carry(&mut self, case: &mut Case) -> Result<(), Wait> {
        let found = case.found;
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
        let asked = case.progress.asked.is_some();
        if !asked && self.ledger.knew_another(&found.path, &found.sha256) {
            let text = tr!(
                "was changed after it had been delivered: look at it yourself",
                "изменено после доставки: посмотри сам",
                "змінено після доставки: подивися сам"
            );
            return self.hand_over(case, "changed", &text);
        }
        let pull = self.post(case, letter)?;
        // An earlier letter has been answered, by hand perhaps: it goes nowhere else.
        let overtaken = case.letters.iter().any(|other| {
            other.name.pr == found.name.pr
                && other.letter.is_ok()
                && other.name.order(&found.name).is_gt()
        });
        if overtaken && !asked {
            return self.log(case, Step::Closed, "overtaken");
        }
        if letter.name.kind == Kind::Review {
            self.copy(case)?;
        }
        self.route(case, letter, &pull)
    }

    /// Puts the letter on the pull request, unless it is there: the agent may have posted it
    /// itself, or an earlier attempt that GitHub did not confirm. Returns the pull request.
    fn post(&mut self, case: &mut Case, letter: &Letter) -> Result<Pull, Wait> {
        let pr = letter.name.pr;
        let key = (case.project.top.clone(), pr);
        // What has been posted is looked up in what GitHub says now.
        let known = self
            .pulls
            .get(&key)
            .filter(|(at, _)| case.progress.posted && at.elapsed() < PULL_FRESH)
            .map(|(_, pull)| pull.clone());
        let pull = match known {
            Some(pull) => pull,
            None => {
                let pull = self
                    .outside
                    .pull(&case.project.top, pr)
                    .ok_or(Wait::GitHub)?;
                self.pulls.insert(key, (Instant::now(), pull.clone()));
                pull
            }
        };
        if case.progress.posted {
            return Ok(pull);
        }
        if pull.comments().any(|comment| letter.is_comment(comment)) {
            self.log(case, Step::Posted, "found")?;
            return Ok(pull);
        }
        self.go_on(case)?;
        let text = self.state.scratch("comment.md");
        store::write_atomic(&text, letter.comment().as_bytes(), 0o600)
            .map_err(|err| Wait::Log(err.to_string()))?;
        let name = &case.project.name;
        self.outside.tell(&format!(
            "post {} to {name} PR #{pr}: {}",
            case.found.file,
            letter.signature()
        ));
        if !self.outside.comment(&case.project.top, pr, &text) {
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
        let text = fs::read(&found.path).map_err(|err| failed(&err))?;
        if fs::read(&to).is_ok_and(|old| old == text) {
            return self.log(case, Step::Copied, "found");
        }
        let newer = fs::metadata(&to)
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| at > found.written);
        if newer {
            return Ok(());
        }
        self.outside
            .tell(&format!("copy {} to {}", found.file, to.display()));
        if !self.state.dry {
            store::write_atomic(&to, &text, 0o644).map_err(|err| failed(&err))?;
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
            // Nothing is left to do, unless a review still asks for something.
            let Some(verdict) = letter.verdict.filter(|verdict| *verdict != Verdict::Ready) else {
                case.told = tr!(
                    "the pull request is closed already",
                    "PR уже закрыт",
                    "PR уже закрито"
                );
                return self.log(case, Step::Closed, "pull request closed");
            };
            let said = verdict.name();
            let text = tr!(
                "verdict {said}, and the pull request is closed already",
                "вердикт {said}, а PR уже закрыт",
                "вердикт {said}, а PR уже закрито"
            );
            return self.hand_over(case, "pull request closed", &text);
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
            let said = verdict.name();
            match verdict {
                Verdict::Ready => {
                    let text = tr!(
                        "verdict {said}: you may merge",
                        "вердикт {said}: можно сливать",
                        "вердикт {said}: можна зливати"
                    );
                    return self.hand_over(case, "ready", &text);
                }
                Verdict::Stop => {
                    let text = tr!(
                        "verdict {said}: you decide",
                        "вердикт {said}: решаешь ты",
                        "вердикт {said}: вирішуєш ти"
                    );
                    return self.hand_over(case, "stop", &text);
                }
                Verdict::Changes if last_round => {
                    let rounds = self.config.rounds;
                    let text = tr!(
                        "verdict {said} after {rounds} rounds: you decide",
                        "вердикт {said} после {rounds} раундов: решаешь ты",
                        "вердикт {said} після {rounds} раундів: вирішуєш ти"
                    );
                    return self.hand_over(case, "rounds", &text);
                }
                Verdict::Changes => {}
            }
        }
        self.wake(case, letter, pull)
    }

    /// Types the sentence about the review to the author.
    fn wake(&mut self, case: &mut Case, letter: &Letter, pull: &Pull) -> Result<(), Wait> {
        let sha256 = case.found.sha256.clone();
        if case.progress.woken {
            return self.log(case, Step::Closed, "woken");
        }
        // The postman ended while it typed this very letter: it may be in the prompt, sent
        // or not.
        if self.state.typing(&sha256) {
            self.unconfirmed(case, "")?;
            self.state.end_typing(&sha256);
            return Ok(());
        }
        self.no_old_programs(case)?;
        let author = match self.author(case, letter, pull)? {
            Ok(author) => author,
            Err(nobody) => return self.hand_over(case, "no author", &nobody),
        };
        let place = author.session.place.clone();
        if !place.starts_with("zellij:") || author.session.container.is_some() {
            let text = tr!(
                "its author is in {place}, where nothing can be typed",
                "автор в {place}, туда печатать нельзя",
                "автор у {place}, туди друкувати не можна"
            );
            return self.hand_over(case, "no pane", &text);
        }
        may_be_woken(&author)?;
        self.go_on(case)?;
        let session = author.session.session_id.clone();
        let sentence = sentence(&letter.name, &case.found.path);
        self.outside.tell(&format!(
            "type to {} {} in {place}: {sentence}",
            author.session.agent, author.sid
        ));
        if !self.state.dry {
            self.state
                .begin_typing(&sha256)
                .map_err(|err| Wait::Log(err.to_string()))?;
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
                let text = tr!(
                    "could not be typed to its author: {why}",
                    "не удалось напечатать автору: {why}",
                    "не вдалося надрукувати автору: {why}"
                );
                self.hand_over(case, "impossible", &text)
            }
            Said::Focused => {
                self.state.end_typing(&sha256);
                return Err(Wait::Focused(place));
            }
            Said::Busy(why) => {
                self.state.end_typing(&sha256);
                return Err(Wait::Busy(why));
            }
        };
        if outcome.is_ok() {
            self.state.end_typing(&sha256);
        }
        outcome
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
            && self.state.set_told_old(&stay).is_ok()
        {
            self.outside.notify(&Wait::Old(stay).why(), "");
        }
        Err(wait)
    }

    /// The author's session: the open one that wrote the latest request or response of the
    /// pull request, as the journal of disp tells. A session may make a pull request from one
    /// branch and go on with another, so the branch decides only when the journal does not:
    /// it does not reach back that far, the session is closed, or several were at work then.
    /// Never a session of the reviewer's agent. Or why there is nobody to wake.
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
        let all: Vec<(PathBuf, Session)> = case
            .rows
            .iter()
            .map(|row| (row.path.clone(), row.session.clone()))
            .collect();
        let open: Vec<&Row> = case
            .rows
            .iter()
            .filter(|row| {
                let session = &row.session;
                !session.ended
                    && session.status != Status::Idle
                    && reviewer != Some(session.agent.as_str())
                    && author.is_none_or(|author| session.agent == author)
                    && row.view != View::Lost
                    && case.project.has(session)
                    && !agents::exited(session)
                    && !handover::moved(session)
                    && (!session.place.starts_with("zellij:") || agents::in_front(session, &all))
            })
            .collect();
        let writers: Vec<&str> = match (last, author) {
            (Some((written, _)), Some(author)) => at_work(case, author, unix(written)),
            _ => Vec::new(),
        };
        let writing: Vec<&Row> = open
            .iter()
            .copied()
            .filter(|row| writers.contains(&row.session.session_id.as_str()))
            .collect();
        let on_branch = |row: &&Row| case.project.has_on_branch(&row.session, &pull.branch);
        let both: Vec<&Row> = writing.iter().copied().filter(on_branch).collect();
        let candidates = if !both.is_empty() {
            both
        } else if !writing.is_empty() && writing.len() == writers.len() {
            writing
        } else {
            open.into_iter().filter(on_branch).collect()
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
            several => Err(Wait::Several(
                several
                    .iter()
                    .map(|row| format!("{} {} ({})", row.session.agent, row.sid, row.session.place))
                    .collect::<Vec<_>>()
                    .join(", "),
            )),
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
        self.log(case, Step::Told, about)?;
        if !case.by_hand {
            let Name { pr, round, kind } = case.found.name;
            let (project, what) = (&case.project.name, kind.title());
            self.outside.notify(
                &format!("{project} PR #{pr} · {what} r{round} {text}"),
                &case.found.path.to_string_lossy(),
            );
        }
        Ok(())
    }

    /// Adds a step to the delivery log. A dry run leaves the task folders alone.
    fn log(&mut self, case: &mut Case, step: Step, detail: &str) -> Result<(), Wait> {
        let entry = Entry {
            ts: config::now(),
            letter: case.found.path.to_string_lossy().into_owned(),
            sha256: case.found.sha256.clone(),
            step,
            detail: detail.to_string(),
        };
        let folder = (!self.state.dry).then(|| folder(case.found));
        let added = self.ledger.append(entry, folder);
        case.progress = self.ledger.progress(&case.found.sha256);
        added.map_err(|err| Wait::Log(err.to_string()))
    }

    /// The pause holds from the moment it is asked for, also in the middle of a letter.
    fn go_on(&self, case: &Case) -> Result<(), Wait> {
        if !case.by_hand && self.state.paused() {
            return Err(Wait::Paused);
        }
        Ok(())
    }
}

/// What the author is told: a sentence of the postman with numbers and a path, nothing of
/// the letter itself. The names in the path have been checked (`crate::letter`).
fn sentence(name: &Name, path: &Path) -> String {
    format!(
        "{} r{} of PR #{} is in {}. Answer it as AGENT_PROTOCOL.md section 5 says.",
        name.kind.title(),
        name.round,
        name.pr,
        path.display()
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

/// The sessions of `agent` in the project of the letter, closed ones too, that were in a turn
/// at the moment `at`, by the journal of disp.
fn at_work<'a>(case: &Case<'a>, agent: &str, at: i64) -> Vec<&'a str> {
    let journal = board::journal(&Paths::from_env(), usize::MAX);
    case.rows
        .iter()
        .map(|row| &row.session)
        .filter(|session| session.agent == agent && case.project.has(session))
        .filter(|session| in_a_turn(&journal, session, at))
        .map(|session| session.session_id.as_str())
        .collect()
}

/// Whether the session was in a turn at the moment `at`. The journal counts whole seconds, so
/// a turn that ended in the same one was going on.
fn in_a_turn(journal: &[JournalEvent], session: &Session, at: i64) -> bool {
    let busy =
        |status: &str| status == Status::Working.as_str() || status == Status::Waiting.as_str();
    journal
        .iter()
        .filter(|event| event.sid == session.session_id && event.agent == session.agent)
        .rfind(|event| event.ts <= at)
        .is_some_and(|event| busy(&event.to) || (event.ts == at && busy(&event.from)))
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
