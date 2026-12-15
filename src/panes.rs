//! zellij pane labels: the pane number and the session title in the pane title.
//!
//! zellij numbers panes in the order they were created, not by their layout, so a table row
//! (`zellij:dev#4`) does not help you find the pane by eye. The label puts the same number
//! on the pane itself: `#4 Session title`. The pane name replaces the title the program
//! sets; after `undo-rename-pane` the program's title comes back.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::{Paths, Settings, env_nonempty};
use crate::detect::{Unanswered, run_until, run_with_timeout};
use crate::model::{Session, Status};
use crate::notify;
use crate::store::{self, Quiet, Store};
use crate::text::clip;
use crate::tr;

/// The longest title in a label: the pane frame would not show a longer one anyway.
const TITLE_MAX: usize = 60;

/// Whether pane labels are on (`DISP_PANE_LABEL=1`).
pub fn enabled(settings: &Settings) -> bool {
    settings.get("DISP_PANE_LABEL") == Some("1")
}

/// The zellij session and the pane number from a place of the form `zellij:session#pane`.
pub fn target(place: &str) -> Option<(&str, &str)> {
    let (session, pane) = place.strip_prefix("zellij:")?.rsplit_once('#')?;
    let known =
        !session.is_empty() && !pane.is_empty() && pane.chars().all(|ch| ch.is_ascii_digit());
    known.then_some((session, pane))
}

/// The label of pane number `pane` for the session: the number and the title, or the task
/// name when there is no title.
pub fn label(pane: &str, session: &Session) -> String {
    let title = if session.title.is_empty() {
        session.label()
    } else {
        clip(&session.title, TITLE_MAX)
    };
    format!("#{pane} {title}").trim_end().to_string()
}

/// Whether a pane title looks like a dispatcher label: a hash, a number, and a space or the
/// end. Such a title must not be taken for a title the agent made up.
pub fn is_label(title: &str) -> bool {
    let Some(rest) = title.strip_prefix('#') else {
        return false;
    };
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && matches!(rest[digits..].chars().next(), None | Some(' '))
}

/// Puts the label on the pane where the session runs. Does nothing if the session is not in
/// zellij.
///
/// With `wait`, the zellij command runs to its end: commands and the panel label panes this way.
/// Without `wait`, it is started and left on its own: the hook must not wait for it.
pub fn apply(session: &Session, wait: bool) {
    let Some((zellij, pane)) = target(&session.place) else {
        return;
    };
    let name = label(pane, session);
    run(
        action(zellij).args(["rename-pane", "-p", &format!("terminal_{pane}"), &name]),
        wait,
    );
}

/// Removes the label from the pane: the title goes back to what the program sets.
pub fn clear(place: &str, wait: bool) {
    let Some((zellij, pane)) = target(place) else {
        return;
    };
    run(
        action(zellij).args(["undo-rename-pane", "-p", &format!("terminal_{pane}")]),
        wait,
    );
}

/// The titles of the terminal panes of a zellij session by pane number. Empty if zellij did
/// not answer.
pub fn titles(zellij: &str) -> HashMap<String, String> {
    let Some(listing) = run_with_timeout(action(zellij).args(["list-panes", "-j"])) else {
        return HashMap::new();
    };
    let panes: Vec<Value> = serde_json::from_str(&listing).unwrap_or_default();
    panes
        .iter()
        .filter(|pane| pane.get("is_plugin").and_then(Value::as_bool) != Some(true))
        .filter_map(|pane| {
            let id = pane.get("id").and_then(Value::as_u64)?;
            let title = pane.get("title").and_then(Value::as_str)?;
            Some((id.to_string(), title.to_string()))
        })
        .collect()
}

/// What the program in a zellij pane last reported of itself by the Program Status
/// Protocol (OSC 7501). zellij 0.46 keeps these reports for each pane and lists them in
/// `list-panes` (`program_status`); an older zellij lists none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The state, in lower case: `idle`, `working`, `blocked`, `done` or `error`.
    pub state: String,
    /// The program that reported, as it names itself: `codex`, `claude-code`.
    pub app: String,
    /// When zellij received the report, in milliseconds since the epoch.
    pub at_ms: i64,
}

/// What the programs in the panes of zellij session `zellij` last reported of themselves
/// ([`Report`]), by pane number, read by `deadline`. Only the report of the program
/// itself counts, not those of its children (subagents, background commands). `Late`
/// when zellij did not answer by then; `Failed` when it failed.
pub fn reports_until(
    zellij: &str,
    deadline: Instant,
) -> Result<HashMap<String, Report>, Unanswered> {
    run_until(action(zellij).args(["list-panes", "-j"]), deadline).map(|listing| reports(&listing))
}

/// [`reports_until`] over `listing`, the output of `list-panes -j`.
fn reports(listing: &str) -> HashMap<String, Report> {
    let panes: Vec<Value> = serde_json::from_str(listing).unwrap_or_default();
    panes
        .iter()
        .filter(|pane| pane.get("is_plugin").and_then(Value::as_bool) != Some(true))
        .filter_map(|pane| {
            let id = pane.get("id").and_then(Value::as_u64)?;
            let own = pane
                .get("program_status")
                .and_then(Value::as_array)?
                .iter()
                .find(|record| record.get("id").is_none_or(Value::is_null))?;
            let text = |key: &str| own.get(key).and_then(Value::as_str).map(str::to_string);
            let report = Report {
                state: text("state")?.to_ascii_lowercase(),
                app: text("app").unwrap_or_default(),
                at_ms: own.get("updated_ms").and_then(Value::as_i64)?,
            };
            Some((id.to_string(), report))
        })
        .collect()
}

/// What the pane at `place` shows now, as plain text; `None` when the place is not a
/// zellij pane or zellij does not answer in time.
pub fn screen(place: &str) -> Option<String> {
    let (zellij, pane) = target(place)?;
    run_with_timeout(action(zellij).args(["dump-screen", "-p", &format!("terminal_{pane}")]))
}

/// What the pane at `place` shows now, read by `deadline`. `Late` when zellij did not
/// answer by then; `Failed` when the place is not a zellij pane or zellij failed.
pub fn screen_until(place: &str, deadline: Instant) -> Result<String, Unanswered> {
    let (zellij, pane) = target(place).ok_or(Unanswered::Failed)?;
    run_until(
        action(zellij).args(["dump-screen", "-p", &format!("terminal_{pane}")]),
        deadline,
    )
}

/// Removes the dispatcher labels from all panes of a zellij session. Returns how many were removed.
pub fn clear_all(zellij: &str) -> usize {
    let labelled: Vec<String> = titles(zellij)
        .into_iter()
        .filter(|(_, title)| is_label(title))
        .map(|(pane, _)| pane)
        .collect();
    for pane in &labelled {
        clear(&format!("zellij:{zellij}#{pane}"), true);
    }
    labelled.len()
}

/// The `zellij action` command for the zellij session where the agent session runs, and the
/// number of its pane. `Err` holds a text for a person on why the pane cannot be reached.
fn pane_action(session: &Session) -> Result<(Command, &str, &str), String> {
    if session.ended {
        return Err(tr!(
            "the session is closed: its pane is gone",
            "сессия закрыта: её панели уже нет",
            "сесію закрито: її панелі вже немає"
        ));
    }
    let Some((zellij, pane)) = target(&session.place) else {
        let place = if session.place.is_empty() {
            "?"
        } else {
            &session.place
        };
        return Err(tr!(
            "this session is not in zellij: {place}",
            "эта сессия не в zellij: {place}",
            "ця сесія не в zellij: {place}"
        ));
    };
    let here = env_nonempty("ZELLIJ_SESSION_NAME");
    let mut command = Command::new("zellij");
    if here.as_deref() != Some(zellij) {
        match zellij_running(zellij) {
            Some(true) => {}
            Some(false) => {
                return Err(tr!(
                    "zellij session «{zellij}» is not running now",
                    "сессии zellij «{zellij}» сейчас нет",
                    "сесії zellij «{zellij}» зараз немає"
                ));
            }
            None => {
                return Err(tr!(
                    "zellij did not list its sessions",
                    "zellij не перечислил свои сессии",
                    "zellij не перелічив свої сесії"
                ));
            }
        }
        command.args(["--session", zellij]);
    }
    command.arg("action");
    Ok((command, zellij, pane))
}

/// Moves the zellij focus to the pane where the session runs. Returns a message for a
/// person: `Ok` says what was done, `Err` why the switch is not possible.
pub fn focus(session: &Session) -> Result<String, String> {
    let (mut command, zellij, pane) = pane_action(session)?;
    command.args(["focus-pane-id", &format!("terminal_{pane}")]);
    let same_session = env_nonempty("ZELLIJ_SESSION_NAME").as_deref() == Some(zellij);
    match run_with_timeout(&mut command) {
        Some(_) if same_session => {
            let place = &session.place;
            Ok(tr!("focus: {place}", "фокус: {place}", "фокус: {place}"))
        }
        Some(_) => Ok(tr!(
            "selected in another zellij session: {zellij}",
            "выбрана в другой сессии zellij: {zellij}",
            "вибрано в іншій сесії zellij: {zellij}"
        )),
        None => Err(tr!(
            "zellij session «{zellij}» has no pane {pane}",
            "в сессии «{zellij}» нет панели {pane}",
            "у сесії «{zellij}» немає панелі {pane}"
        )),
    }
}

/// Answers the agent of the session in file `path` with its default answer: presses
/// Enter in its zellij pane.
///
/// When Claude Code or Codex asks for permission, the first answer, "yes", is selected,
/// and Enter chooses it. Enter may go only while the agent waits: otherwise it would
/// send whatever is typed in the prompt. So the record is read again here, under the
/// lock of the state, and without the lock no Enter goes at all: nothing may change the
/// record while it is checked and Enter goes.
///
/// agy tells nothing of its questions, so for it the pane itself must show one now
/// (`crate::agents::agy_question`), whatever the record says, and it must be the
/// question that was shown to you: `shown` is `Session::shown_question` of the row
/// you answered, as the list showed it, and empty when it showed no question. Reading
/// the pane takes a while, and a hook that waited too long for the lock goes on without
/// it, so after the pane everything the records decide is checked once more
/// (`crate::agents::agy_still_asked`).
pub fn approve(path: &Path, shown: &str) -> Result<String, String> {
    approve_in(&Store::new(Paths::from_env()), path, shown)
}

/// [`approve`] with the state in `store`.
pub(crate) fn approve_in(store: &Store, path: &Path, shown: &str) -> Result<String, String> {
    let Some(_lock) = store.try_lock() else {
        return Err(tr!(
            "the list is busy: try again in a moment",
            "список занят: попробуй через мгновение",
            "список зайнятий: спробуй за мить"
        ));
    };
    let gone = || {
        tr!(
            "this session is no longer in the list",
            "этой сессии уже нет в списке",
            "цієї сесії вже немає в списку"
        )
    };
    let Some(session) = store::read_session(path) else {
        return Err(gone());
    };
    let agy = session.agent == crate::antigravity::AGENT;
    if !agy && (session.status != Status::Waiting || session.ended) {
        return Err(tr!(
            "the agent is not asking anything now",
            "агент сейчас ничего не спрашивает",
            "агент зараз нічого не питає"
        ));
    }
    let (mut command, _zellij, pane) = pane_action(&session)?;
    if agy {
        crate::agents::agy_question(store, &session, shown)?;
        crate::agents::agy_still_asked(store, path, &session, shown)?;
    }
    command.args(["write", "-p", &format!("terminal_{pane}"), "13"]);
    match run_with_timeout(&mut command) {
        Some(_) => {
            let place = &session.place;
            Ok(tr!(
                "default answer sent: {place}",
                "ответ по умолчанию отправлен: {place}",
                "відповідь за замовчуванням надіслано: {place}"
            ))
        }
        None => Err(tr!(
            "could not press Enter in pane {pane}",
            "не удалось нажать Enter в панели {pane}",
            "не вдалося натиснути Enter у панелі {pane}"
        )),
    }
}

/// The longest text [`say`] types, in characters.
pub const SAY_MAX: usize = 1000;

/// How long [`say`] lets the agent take in the pasted text before it presses Enter.
const SAY_ENTER_DELAY: Duration = Duration::from_millis(300);

/// How long [`say`] waits for the lock of the state with no hook waiting for it.
const SAY_LOCK_WAIT: Duration = Duration::from_secs(3);

/// How long [`say`] may check under the lock before it types.
const SAY_READ_BUDGET: Duration = Duration::from_millis(1000);

/// By when, from the moment the lock was taken, [`say`] must have typed: a hook that came
/// meanwhile waits three seconds and then writes without the lock.
const SAY_LOCK_BUDGET: Duration = Duration::from_millis(2000);

/// How long after the Enter [`say`] waits for the agent to begin its turn, before it lets
/// the next message into the pane.
const SAY_TAKEN_WAIT: Duration = Duration::from_secs(2);

/// How often [`say`] looks whether the turn began.
const SAY_TAKEN_STEP: Duration = Duration::from_millis(20);

/// Why [`say`] did not deliver its text. Each kind has its own exit code in `disp say`,
/// so that a caller tells "try again later" from "impossible" and from "typed, but not
/// sent".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing was typed, and nothing will be for this session as it is: it is closed,
    /// its conversation goes on in another session, its turn failed, it is not in zellij,
    /// its pane shows another program or session.
    Cannot(String),
    /// Nothing was typed, not now: the agent works or waits for you, the session changed
    /// while it was looked at, another message is being typed into the pane, the list is
    /// busy, or zellij did not answer.
    Busy(String),
    /// Nothing was typed: the pane is in the focus of a zellij client, where a person
    /// may be typing.
    Focused(String),
    /// The text was or may have been pasted into the prompt, but it is not known to be
    /// sent: zellij did not confirm the paste or the Enter, or a check before the Enter
    /// failed. The text may wait in the prompt, so calling again could add it a second
    /// time.
    Unsent(String),
}

impl Refusal {
    /// The text for a person.
    pub fn text(&self) -> &str {
        match self {
            Refusal::Cannot(text)
            | Refusal::Busy(text)
            | Refusal::Focused(text)
            | Refusal::Unsent(text) => text,
        }
    }
}

/// Whether `text` may be typed by [`say`]: one line, without control characters, of at
/// most [`SAY_MAX`] characters. A control character would reach the agent as a key.
pub fn sayable(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= SAY_MAX
        && !text.chars().any(char::is_control)
}

/// Types `text` into the zellij pane of the session in file `path`, then presses Enter:
/// a message to an agent that has finished its turn.
///
/// The text goes only to a session that is done and open, whose conversation has not moved
/// to another one (`crate::handover`), alone in front of its pane
/// (`crate::agents::in_front`), whose pane still runs the agent itself as its foreground
/// program (`pane_command`, never a shell or an editor), whose agent does not report
/// that it works or waits, and whose pane no zellij client has in focus. The text is
/// pasted (bracketed paste), so that none of its characters acts as a key.
///
/// All of it is checked twice, right before the paste and right before the Enter
/// (`clear_to_type`), each time under the lock of the state with no hook waiting for it
/// (`Store::quiet_lock`), so the record cannot change between the check and the key.
/// The slow look-up of the zellij session is done before the lock, and the lock is free
/// between the two: other sessions' hooks are not held up.
///
/// One message at a time goes into a pane (`Store::typing_lock`): while one is being typed,
/// another is refused. After the Enter the pane is kept until the agent's hook tells that
/// the turn began, for `SAY_TAKEN_WAIT` at most: till then the session still looks done.
///
/// zellij cannot hold the pane as it was: a client that focuses it, or a program that
/// changes in it, after zellij answered and before it takes the input is not seen. That
/// is the time of one or two calls of `zellij`, tens of milliseconds each.
pub fn say(path: &Path, text: &str) -> Result<String, Refusal> {
    say_in(&Store::new(Paths::from_env()), path, text)
}

/// [`say`] with the state in `store`.
pub(crate) fn say_in(store: &Store, path: &Path, text: &str) -> Result<String, Refusal> {
    if !sayable(text) {
        return Err(Refusal::Cannot(tr!(
            "the text must be one line without control characters, at most {SAY_MAX} characters",
            "текст должен быть одной строкой без управляющих символов, не длиннее {SAY_MAX} знаков",
            "текст має бути одним рядком без керівних символів, не довшим за {SAY_MAX} знаків"
        )));
    }
    let seen = store::read_session(path).ok_or_else(not_listed)?;
    sayable_session(&seen)?;
    let (zellij, pane) = zellij_pane(&seen)?;
    let place = seen.place.as_str();
    let target = format!("terminal_{pane}");
    let _typing = store
        .typing_lock(place)
        .map_err(|err| {
            Refusal::Cannot(tr!(
                "pane {place} cannot be locked: {err}",
                "не удалось заблокировать панель {place}: {err}",
                "не вдалося заблокувати панель {place}: {err}"
            ))
        })?
        .ok_or_else(|| {
            Refusal::Busy(tr!(
                "another message is being typed into pane {place}",
                "в панель {place} сейчас печатается другое сообщение",
                "у панель {place} зараз друкується інше повідомлення"
            ))
        })?;

    let (quiet, until) = clear_to_type(store, path, &seen, zellij, pane)?;
    // `--`: a text that begins with a hyphen is the text, not an option of zellij, which
    // would print its help instead and type nothing.
    let pasted = run_until(
        action(zellij).args(["paste", "-p", &target, "--", text]),
        until,
    );
    drop(quiet);
    // zellij may have taken the text and failed after that, so anything but a plain
    // success leaves it open whether the text is in the prompt.
    if !pasted.is_ok_and(|output| output.trim().is_empty()) {
        return Err(Refusal::Unsent(tr!(
            "zellij did not confirm the text in pane {place}: it may wait in the prompt, unsent",
            "zellij не подтвердил текст в панели {place}: он может ждать в строке ввода неотправленным",
            "zellij не підтвердив текст у панелі {place}: він може чекати в рядку введення невідправленим"
        )));
    }

    std::thread::sleep(SAY_ENTER_DELAY);
    let unsent = |why: &str| {
        Refusal::Unsent(tr!(
            "{why}; the text waits in the prompt of pane {place}, unsent",
            "{why}; текст ждёт в строке ввода панели {place}, не отправлен",
            "{why}; текст чекає в рядку введення панелі {place}, не надісланий"
        ))
    };
    let (quiet, until) = clear_to_type(store, path, &seen, zellij, pane)
        .map_err(|refusal| unsent(refusal.text()))?;
    let entered = run_until(action(zellij).args(["write", "-p", &target, "13"]), until);
    drop(quiet);
    entered.map_err(|_| {
        unsent(&tr!(
            "zellij did not confirm the Enter",
            "zellij не подтвердил Enter",
            "zellij не підтвердив Enter"
        ))
    })?;
    let by = Instant::now() + SAY_TAKEN_WAIT;
    while Instant::now() < by
        && store::read_session(path).is_some_and(|session| session.rev == seen.rev)
    {
        std::thread::sleep(SAY_TAKEN_STEP);
    }
    Ok(tr!(
        "sent: {place}",
        "отправлено: {place}",
        "надіслано: {place}"
    ))
}

/// Checks, right before [`say`] types, that pane `pane` of zellij session `zellij` may be
/// typed into for the session in file `path`, which must still be as `seen`. Returns the
/// lock to hold while typing, and the moment by which the typing must be over.
///
/// The focus, which a person changes at any moment, is asked of zellij last.
fn clear_to_type(
    store: &Store,
    path: &Path,
    seen: &Session,
    zellij: &str,
    pane: &str,
) -> Result<(Quiet, Instant), Refusal> {
    let place = seen.place.as_str();
    let quiet = store.quiet_lock(SAY_LOCK_WAIT).ok_or_else(|| {
        Refusal::Busy(tr!(
            "the list is busy: try again in a moment",
            "список занят: попробуй через мгновение",
            "список зайнятий: спробуй за мить"
        ))
    })?;
    // The record must be the one read before the lock: a hook that came in meanwhile may
    // have begun a turn.
    let now = store::read_session(path).ok_or_else(not_listed)?;
    if now.rev != seen.rev {
        return Err(Refusal::Busy(tr!(
            "the session changed while it was looked at",
            "сессия изменилась, пока её проверяли",
            "сесія змінилася, поки її перевіряли"
        )));
    }
    // Not every change makes a new revision: a handover closes the session without one
    // (`crate::handover`). So what the session is now decides, not what it was.
    sayable_session(&now)?;
    if !crate::agents::in_front(&now, &store.all()) {
        return Err(Refusal::Cannot(tr!(
            "pane {place} does not show this session now",
            "панель {place} сейчас показывает не эту сессию",
            "панель {place} зараз показує не цю сесію"
        )));
    }
    let unanswered = || {
        Refusal::Busy(tr!(
            "zellij session «{zellij}» did not answer",
            "сессия zellij «{zellij}» не ответила",
            "сесія zellij «{zellij}» не відповіла"
        ))
    };
    let reads = quiet.since() + SAY_READ_BUDGET;
    let listing =
        run_until(action(zellij).args(["list-panes", "-j"]), reads).map_err(|_| unanswered())?;
    shows_agent(&listing, zellij, pane, seen)?;
    let clients =
        run_until(action(zellij).args(["list-clients"]), reads).map_err(|_| unanswered())?;
    if focused(&clients, pane) {
        return Err(Refusal::Focused(tr!(
            "pane {place} is in focus: someone may be typing there",
            "панель {place} в фокусе: там могут печатать",
            "панель {place} у фокусі: там можуть друкувати"
        )));
    }
    // The lock holds the record, not the transcript: the conversation may have moved while
    // zellij answered.
    if crate::handover::moved(&now) {
        return Err(goes_on_elsewhere());
    }
    if Instant::now() >= reads {
        return Err(unanswered());
    }
    let until = quiet.since() + SAY_LOCK_BUDGET;
    Ok((quiet, until))
}

/// Whether pane `pane` of `listing`, the output of `list-panes -j` in zellij session
/// `zellij`, runs the agent of `session` itself, and the agent does not report that it
/// works or waits.
fn shows_agent(listing: &str, zellij: &str, pane: &str, session: &Session) -> Result<(), Refusal> {
    let place = session.place.as_str();
    let agent = session.agent.as_str();
    let shown = pane_shown(listing, pane).ok_or_else(|| {
        Refusal::Cannot(tr!(
            "zellij session «{zellij}» has no pane {pane}",
            "в сессии «{zellij}» нет панели {pane}",
            "у сесії «{zellij}» немає панелі {pane}"
        ))
    })?;
    if shown.exited {
        return Err(Refusal::Cannot(tr!(
            "the program in pane {place} has exited",
            "программа в панели {place} завершилась",
            "програма в панелі {place} завершилася"
        )));
    }
    let running = shown.running.as_deref().unwrap_or("?");
    if !runs_agent(running, agent) {
        return Err(Refusal::Cannot(tr!(
            "pane {place} runs «{running}», not {agent}",
            "в панели {place} работает «{running}», а не {agent}",
            "у панелі {place} працює «{running}», а не {agent}"
        )));
    }
    match reports(listing).get(pane) {
        Some(report) if matches!(report.state.as_str(), "working" | "blocked") => {
            let state = &report.state;
            Err(Refusal::Busy(tr!(
                "the agent reports it is {state}",
                "агент сообщает, что он {state}",
                "агент повідомляє, що він {state}"
            )))
        }
        _ => Ok(()),
    }
}

/// The refusal for a session whose record is gone.
fn not_listed() -> Refusal {
    Refusal::Cannot(tr!(
        "this session is no longer in the list",
        "этой сессии уже нет в списке",
        "цієї сесії вже немає в списку"
    ))
}

/// The refusal for a session whose conversation has moved to another one.
fn goes_on_elsewhere() -> Refusal {
    Refusal::Cannot(tr!(
        "the conversation goes on in another session",
        "разговор продолжается в другой сессии",
        "розмова триває в іншій сесії"
    ))
}

/// Whether [`say`] may type for `session` as its record stands, done and open, with its
/// conversation still in it: after a handover the pane shows another session.
fn sayable_session(session: &Session) -> Result<(), Refusal> {
    if crate::handover::moved(session) {
        return Err(goes_on_elsewhere());
    }
    if session.ended || crate::agents::exited(session) {
        return Err(Refusal::Cannot(tr!(
            "the session is closed: its pane is gone",
            "сессия закрыта: её панели уже нет",
            "сесію закрито: її панелі вже немає"
        )));
    }
    match session.status {
        Status::Done => Ok(()),
        Status::Error => Err(Refusal::Cannot(tr!(
            "the turn of the agent failed: look at it yourself",
            "ход агента окончился ошибкой: посмотри сам",
            "хід агента закінчився помилкою: подивися сам"
        ))),
        status => {
            let status = status.as_str();
            Err(Refusal::Busy(tr!(
                "the agent has not finished its turn: {status}",
                "агент не закончил ход: {status}",
                "агент не закінчив хід: {status}"
            )))
        }
    }
}

/// The zellij session and the pane of `session`, once the zellij session is known to
/// run. A look-up that zellij did not answer is "not now", unlike a listing without the
/// session.
fn zellij_pane(session: &Session) -> Result<(&str, &str), Refusal> {
    let Some((zellij, pane)) = target(&session.place) else {
        let place = if session.place.is_empty() {
            "?"
        } else {
            &session.place
        };
        return Err(Refusal::Cannot(tr!(
            "this session is not in zellij: {place}",
            "эта сессия не в zellij: {place}",
            "ця сесія не в zellij: {place}"
        )));
    };
    match zellij_running(zellij) {
        Some(true) => Ok((zellij, pane)),
        Some(false) => Err(Refusal::Cannot(tr!(
            "zellij session «{zellij}» is not running now",
            "сессии zellij «{zellij}» сейчас нет",
            "сесії zellij «{zellij}» зараз немає"
        ))),
        None => Err(Refusal::Busy(tr!(
            "zellij did not list its sessions",
            "zellij не перечислил свои сессии",
            "zellij не перелічив свої сесії"
        ))),
    }
}

/// Whether zellij session `zellij` runs: `Some(true)` for the one this program runs in,
/// otherwise by `zellij list-sessions`; `None` when zellij did not answer.
fn zellij_running(zellij: &str) -> Option<bool> {
    if env_nonempty("ZELLIJ_SESSION_NAME").as_deref() == Some(zellij) {
        return Some(true);
    }
    // zellij reports a missing session as text and leaves the exit code at zero.
    let sessions = run_with_timeout(Command::new("zellij").args(["list-sessions", "-n", "-s"]))?;
    Some(sessions.lines().any(|name| name.trim() == zellij))
}

/// What `list-panes` tells of one terminal pane ([`pane_shown`]).
#[derive(Debug, PartialEq, Eq)]
struct Shown {
    /// The program in front of the pane now (`pane_command`), if zellij tells it.
    running: Option<String>,
    /// The command of the pane has exited, and zellij holds the pane: Enter there would
    /// start the command anew.
    exited: bool,
}

/// What `listing`, the output of `list-panes -j`, tells of terminal pane `pane`; `None`
/// when there is no such pane. Only `pane_command` tells what runs in front of the pane
/// now: `terminal_command` is what the pane was started with, and stays after it exits.
fn pane_shown(listing: &str, pane: &str) -> Option<Shown> {
    let panes: Vec<Value> = serde_json::from_str(listing).unwrap_or_default();
    let found = panes.iter().find(|entry| {
        entry.get("is_plugin").and_then(Value::as_bool) != Some(true)
            && entry
                .get("id")
                .and_then(Value::as_u64)
                .map(|id| id.to_string())
                == Some(pane.to_string())
    })?;
    let flag = |key: &str| found.get(key).and_then(Value::as_bool) == Some(true);
    Some(Shown {
        running: found
            .get("pane_command")
            .and_then(Value::as_str)
            .filter(|command| !command.trim().is_empty())
            .map(str::to_string),
        exited: flag("exited") || flag("is_held"),
    })
}

/// Whether `running`, what runs in front of a pane, is the program of `agent`: the agent's
/// name, which is also the name of its program (`claude`, `codex`, `gemini`, `agy`), is
/// the program itself, without its directory, or the script that node runs. An agent's
/// name elsewhere, as a file an editor has open or a module node loads first, does not
/// count.
fn runs_agent(running: &str, agent: &str) -> bool {
    let is_agent = |word: &str| word.rsplit('/').next() == Some(agent);
    let mut words = running.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    is_agent(program)
        || matches!(program.rsplit('/').next(), Some("node" | "nodejs"))
            && words
                .find(|word| !plain_node_option(word))
                .is_some_and(|script| !script.starts_with('-') && is_agent(script))
}

/// Whether `word` is an option of node after which the script still comes: one that takes
/// no separate value and runs nothing itself. Any other option (`--require <module>`,
/// `--eval=<code>`) leaves it unknown which word is the script, so [`runs_agent`] takes
/// none.
fn plain_node_option(word: &str) -> bool {
    word == "--no-warnings"
        || word.starts_with("--no-warnings=")
        || word.starts_with("--max-old-space-size=")
}

/// Whether terminal pane `pane` is in the focus of a zellij client, by `clients`, the
/// output of `list-clients`: a header, then a line for each client whose second column
/// is its focused pane, as `terminal_4`.
fn focused(clients: &str, pane: &str) -> bool {
    let target = format!("terminal_{pane}");
    clients
        .lines()
        .skip(1)
        .any(|line| line.split_whitespace().nth(1) == Some(target.as_str()))
}

/// The command `zellij --session <session> action`.
fn action(zellij: &str) -> Command {
    let mut command = Command::new("zellij");
    command.args(["--session", zellij, "action"]);
    command
}

fn run(command: &mut Command, wait: bool) {
    if wait {
        let _ = run_with_timeout(command);
    } else {
        notify::spawn(command, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_one_line_of_plain_text() {
        assert!(sayable("Review r2 of PR #46 is in /w/_docs/tasks/x/r2.md."));
        assert!(!sayable(""));
        assert!(!sayable("   "));
        assert!(!sayable("two\nlines"));
        assert!(!sayable("enter\r"));
        assert!(!sayable("escape \u{1b}[A"));
        assert!(!sayable("tab\there"));
        assert!(sayable(&"я".repeat(SAY_MAX)));
        assert!(!sayable(&"я".repeat(SAY_MAX + 1)));
    }

    #[test]
    fn what_runs_in_front_of_a_pane_is_read_from_the_listing() {
        // As zellij 0.46 lists them: a plugin with the same number, a pane where Codex
        // runs, a shell, a pane whose command has exited and is held, a pane from a
        // zellij without `pane_command`, and a held pane flagged only as held.
        let listing = r#"[
            {"id": 3, "is_plugin": true, "pane_command": "codex"},
            {"id": 3, "is_plugin": false, "terminal_command": null, "exited": false,
             "pane_command": "/home/u/.npm/bin/codex resume"},
            {"id": 4, "is_plugin": false, "pane_command": "/usr/bin/zsh"},
            {"id": 5, "is_plugin": false, "exited": true, "pane_command": null,
             "terminal_command": "codex"},
            {"id": 6, "is_plugin": false, "terminal_command": "claude --resume"},
            {"id": 7, "is_plugin": false, "is_held": true, "pane_command": "claude"}
        ]"#;
        let shown = |pane: &str| pane_shown(listing, pane);
        let running = |command: &str| Shown {
            running: Some(command.to_string()),
            exited: false,
        };
        assert_eq!(shown("3"), Some(running("/home/u/.npm/bin/codex resume")));
        assert_eq!(shown("4"), Some(running("/usr/bin/zsh")));
        // The command the pane was started with is no sign of what runs there now.
        assert_eq!(
            shown("5"),
            Some(Shown {
                running: None,
                exited: true
            })
        );
        assert_eq!(
            shown("6"),
            Some(Shown {
                running: None,
                exited: false
            })
        );
        assert_eq!(shown("7").map(|pane| pane.exited), Some(true));
        assert_eq!(shown("8"), None);
        assert_eq!(pane_shown("not json", "3"), None);
    }

    #[test]
    fn only_the_agent_itself_takes_the_text() {
        assert!(runs_agent("/home/u/.npm/bin/codex resume", "codex"));
        assert!(runs_agent("claude --resume", "claude"));
        assert!(runs_agent("agy", "agy"));
        // Through node, the agent is the script.
        assert!(runs_agent("node /home/u/.npm-global/bin/claude", "claude"));
        assert!(runs_agent(
            "node --no-warnings /usr/lib/node_modules/.bin/gemini",
            "gemini"
        ));
        assert!(runs_agent(
            "/usr/bin/nodejs --max-old-space-size=8192 --no-warnings=DEP0040 /w/bin/codex exec",
            "codex"
        ));
        // An option that takes a value, or runs code itself, hides which word is the
        // script.
        assert!(!runs_agent(
            "node --require /work/codex /work/viewer.js",
            "codex"
        ));
        assert!(!runs_agent("node -r /work/codex /work/viewer.js", "codex"));
        assert!(!runs_agent("node --require=/work/codex", "codex"));
        assert!(!runs_agent("node --eval=1 /work/codex", "codex"));
        assert!(!runs_agent("bun codex", "codex"));
        // Its name anywhere else is a file, not the program.
        assert!(!runs_agent("vim /work/codex", "codex"));
        assert!(!runs_agent("less /w/claude", "claude"));
        assert!(!runs_agent("zsh -c claude", "claude"));
        assert!(!runs_agent("node /w/server.js claude", "claude"));
        assert!(!runs_agent("/usr/bin/zsh", "claude"));
        assert!(!runs_agent("", "claude"));
        assert!(!runs_agent("claude-code-helper", "claude"));
        assert!(!runs_agent("codex", "claude"));
    }

    #[test]
    fn the_focus_of_every_client_counts() {
        let clients = "CLIENT_ID  ZELLIJ_PANE_ID RUNNING_COMMAND\n\
                       1          terminal_7     claude --resume\n\
                       2          plugin_3       \n\
                       3          terminal_12    zsh\n";
        assert!(focused(clients, "7"));
        assert!(focused(clients, "12"));
        assert!(!focused(clients, "3"));
        assert!(!focused(clients, "1"));
        assert!(!focused(clients, "71"));
        // A session with no client attached: only the header.
        assert!(!focused("CLIENT_ID  ZELLIJ_PANE_ID RUNNING_COMMAND\n", "7"));
    }

    #[test]
    fn the_report_of_the_program_itself_is_read_for_each_pane() {
        // As zellij 0.46 lists them: a plugin, a pane whose program reports with a child
        // record, a shell that reports nothing, and a pane from an older zellij.
        let listing = r#"[
          {"id": 0, "is_plugin": true, "program_status": [{"id": null, "state": "Working", "app": "x", "updated_ms": 1}]},
          {"id": 4, "is_plugin": false, "program_status": [
            {"id": "b1l3arhv5", "state": "Working", "app": "claude-code", "title": "tests", "updated_ms": 1796947466000},
            {"id": null, "state": "Blocked", "kind": "permission", "app": "codex", "msg": null, "updated_ms": 1796947466709}
          ]},
          {"id": 6, "is_plugin": false, "program_status": []},
          {"id": 7, "is_plugin": false},
          {"id": 8, "is_plugin": false, "program_status": [{"state": "Done", "updated_ms": 1796947264839}]}
        ]"#;
        let found = reports(listing);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(
            found.get("4"),
            Some(&Report {
                state: "blocked".to_string(),
                app: "codex".to_string(),
                at_ms: 1796947466709,
            })
        );
        // A record without an id is the program's own; one without an app names none.
        assert_eq!(
            found
                .get("8")
                .map(|report| (report.state.as_str(), report.app.as_str())),
            Some(("done", ""))
        );
        assert!(reports("not json").is_empty());
    }

    fn session(title: &str) -> Session {
        Session {
            task: "trading-system".to_string(),
            branch: "dev".to_string(),
            title: title.to_string(),
            ..Session::default()
        }
    }

    #[test]
    fn zellij_place_is_parsed() {
        assert_eq!(target("zellij:dev#4"), Some(("dev", "4")));
        assert_eq!(target("zellij:work#2#17"), Some(("work#2", "17")));
        assert_eq!(target("zellij:dev#?"), None);
        assert_eq!(target("zellij:?#3"), Some(("?", "3")));
        assert_eq!(target("vscode"), None);
        assert_eq!(target("tmux:%3"), None);
    }

    #[test]
    fn label_is_number_and_title() {
        assert_eq!(
            label("4", &session("Графика в Zellij")),
            "#4 Графика в Zellij"
        );
        // Without a title, the task with its branch, as in the table.
        assert_eq!(label("35", &session("")), "#35 trading-system@dev");
        assert_eq!(label("7", &Session::default()), "#7");
        let long = label("4", &session(&"я".repeat(200)));
        assert_eq!(long.chars().count(), 3 + TITLE_MAX);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn own_labels_are_recognised() {
        assert!(is_label("#4 Графика в Zellij"));
        assert!(is_label("#35"));
        assert!(!is_label("PR #38 code review"));
        assert!(!is_label("#review"));
        assert!(!is_label("#4x"));
        assert!(!is_label("Графика в Zellij"));
    }
}
