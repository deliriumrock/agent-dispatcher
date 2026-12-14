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
use crate::store::{self, Store};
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
        // zellij reports a missing session as text and leaves the exit code at zero.
        let sessions = run_with_timeout(Command::new("zellij").args(["list-sessions", "-n", "-s"]));
        let exists = sessions.is_some_and(|list| list.lines().any(|name| name.trim() == zellij));
        if !exists {
            return Err(tr!(
                "zellij session «{zellij}» is not running now",
                "сессии zellij «{zellij}» сейчас нет",
                "сесії zellij «{zellij}» зараз немає"
            ));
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

/// Why [`say`] typed nothing. Each kind has its own exit code in `disp say`, so that a
/// caller tells "try again later" from "impossible".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not for this session as it is: it is closed, its turn failed, it is not in
    /// zellij, or its pane shows another program.
    Cannot(String),
    /// Not now: the agent works or waits for you, or the list is busy.
    Busy(String),
    /// The pane is in the focus of a zellij client: a person may be typing there.
    Focused(String),
}

impl Refusal {
    /// The text for a person.
    pub fn text(&self) -> &str {
        match self {
            Refusal::Cannot(text) | Refusal::Busy(text) | Refusal::Focused(text) => text,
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
/// The record is read again under the lock of the state, as for [`approve`], and the
/// text goes only to a session that is done, open, and alone in front of its pane
/// (`crate::agents::in_front`). The pane must run the agent itself, not a shell it left
/// (`pane_command` in `list-panes`), the agent must not report that it works or waits,
/// and no zellij client may have the pane in focus: a person may be typing there. The
/// text is pasted (bracketed paste), so that none of its characters acts as a key.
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
    let Some(_lock) = store.try_lock() else {
        return Err(Refusal::Busy(tr!(
            "the list is busy: try again in a moment",
            "список занят: попробуй через мгновение",
            "список зайнятий: спробуй за мить"
        )));
    };
    let Some(session) = store::read_session(path) else {
        return Err(Refusal::Cannot(tr!(
            "this session is no longer in the list",
            "этой сессии уже нет в списке",
            "цієї сесії вже немає в списку"
        )));
    };
    if session.ended || crate::agents::exited(&session) {
        return Err(Refusal::Cannot(tr!(
            "the session is closed: its pane is gone",
            "сессия закрыта: её панели уже нет",
            "сесію закрито: її панелі вже немає"
        )));
    }
    match session.status {
        Status::Done => {}
        Status::Error => {
            return Err(Refusal::Cannot(tr!(
                "the turn of the agent failed: look at it yourself",
                "ход агента окончился ошибкой: посмотри сам",
                "хід агента закінчився помилкою: подивися сам"
            )));
        }
        status => {
            let status = status.as_str();
            return Err(Refusal::Busy(tr!(
                "the agent has not finished its turn: {status}",
                "агент не закончил ход: {status}",
                "агент не закінчив хід: {status}"
            )));
        }
    }
    let (_, zellij, pane) = pane_action(&session).map_err(Refusal::Cannot)?;
    let place = session.place.as_str();
    if !crate::agents::in_front(&session, &store.all()) {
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
    let listing =
        run_with_timeout(action(zellij).args(["list-panes", "-j"])).ok_or_else(unanswered)?;
    let Some(running) = pane_command(&listing, pane) else {
        return Err(Refusal::Cannot(tr!(
            "zellij session «{zellij}» has no pane {pane}",
            "в сессии «{zellij}» нет панели {pane}",
            "у сесії «{zellij}» немає панелі {pane}"
        )));
    };
    if !runs_agent(&running, &session.agent) {
        let agent = &session.agent;
        return Err(Refusal::Cannot(tr!(
            "pane {place} runs «{running}», not {agent}",
            "в панели {place} работает «{running}», а не {agent}",
            "у панелі {place} працює «{running}», а не {agent}"
        )));
    }
    if let Some(report) = reports(&listing).get(pane)
        && matches!(report.state.as_str(), "working" | "blocked")
    {
        let state = &report.state;
        return Err(Refusal::Busy(tr!(
            "the agent reports it is {state}",
            "агент сообщает, что он {state}",
            "агент повідомляє, що він {state}"
        )));
    }
    let clients = run_with_timeout(action(zellij).args(["list-clients"])).ok_or_else(unanswered)?;
    if focused(&clients, pane) {
        return Err(Refusal::Focused(tr!(
            "pane {place} is in focus: someone may be typing there",
            "панель {place} в фокусе: там могут печатать",
            "панель {place} у фокусі: там можуть друкувати"
        )));
    }
    let target = format!("terminal_{pane}");
    let failed = || {
        Refusal::Cannot(tr!(
            "could not type into pane {place}",
            "не удалось напечатать в панели {place}",
            "не вдалося надрукувати в панелі {place}"
        ))
    };
    run_with_timeout(action(zellij).args(["paste", "-p", &target, text])).ok_or_else(failed)?;
    std::thread::sleep(SAY_ENTER_DELAY);
    run_with_timeout(action(zellij).args(["write", "-p", &target, "13"])).ok_or_else(failed)?;
    Ok(tr!(
        "sent: {place}",
        "отправлено: {place}",
        "надіслано: {place}"
    ))
}

/// What runs in front of terminal pane `pane` by `listing`, the output of `list-panes
/// -j`: its `pane_command`, or its `terminal_command` from a zellij that lists no
/// `pane_command`. `None` when there is no such pane.
fn pane_command(listing: &str, pane: &str) -> Option<String> {
    let panes: Vec<Value> = serde_json::from_str(listing).unwrap_or_default();
    let found = panes.iter().find(|entry| {
        entry.get("is_plugin").and_then(Value::as_bool) != Some(true)
            && entry
                .get("id")
                .and_then(Value::as_u64)
                .map(|id| id.to_string())
                == Some(pane.to_string())
    })?;
    let text = |key: &str| found.get(key).and_then(Value::as_str).map(str::to_string);
    Some(
        text("pane_command")
            .or_else(|| text("terminal_command"))
            .unwrap_or_default(),
    )
}

/// Whether `running`, what runs in front of a pane, is the program of `agent`: one of
/// its words, without its directory, is the agent's name, which is also the name of its
/// program (`claude`, `codex`, `gemini`, `agy`). A shell the agent has left is not.
fn runs_agent(running: &str, agent: &str) -> bool {
    running
        .split_whitespace()
        .any(|word| word.rsplit('/').next() == Some(agent))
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
        // runs, a shell, and a pane from a zellij without `pane_command`.
        let listing = r#"[
            {"id": 3, "is_plugin": true, "pane_command": "codex"},
            {"id": 3, "is_plugin": false, "terminal_command": null,
             "pane_command": "/home/u/.npm/bin/codex resume"},
            {"id": 4, "is_plugin": false, "pane_command": "/usr/bin/zsh"},
            {"id": 5, "is_plugin": false, "terminal_command": "claude --resume"},
            {"id": 6, "is_plugin": false}
        ]"#;
        assert_eq!(
            pane_command(listing, "3").as_deref(),
            Some("/home/u/.npm/bin/codex resume")
        );
        assert_eq!(pane_command(listing, "4").as_deref(), Some("/usr/bin/zsh"));
        assert_eq!(
            pane_command(listing, "5").as_deref(),
            Some("claude --resume")
        );
        assert_eq!(pane_command(listing, "6").as_deref(), Some(""));
        assert_eq!(pane_command(listing, "7"), None);
        assert_eq!(pane_command("not json", "3"), None);
    }

    #[test]
    fn only_the_agent_itself_takes_the_text() {
        assert!(runs_agent("/home/u/.npm/bin/codex resume", "codex"));
        assert!(runs_agent("claude --resume", "claude"));
        assert!(runs_agent("agy", "agy"));
        assert!(!runs_agent("/usr/bin/zsh", "claude"));
        assert!(!runs_agent("", "claude"));
        assert!(!runs_agent("claude-code-helper", "claude"));
        assert!(!runs_agent("vim /w/claude.md", "claude"));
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
