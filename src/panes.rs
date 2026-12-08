//! Подписи панелей zellij: номер панели и название сессии в заголовке панели.
//!
//! Номера панелей в zellij идут в порядке создания, а не по расположению, поэтому
//! по строке таблицы (`zellij:dev#4`) панель глазами не найти. Подпись ставит этот же
//! номер на саму панель: `#4 Название сессии`. Имя панели заменяет заголовок, который
//! ставит программа; после `undo-rename-pane` заголовок программы возвращается.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use serde_json::Value;

use crate::config::{Paths, Settings, env_nonempty};
use crate::detect::{Unanswered, run_until, run_with_timeout};
use crate::model::{Session, Status};
use crate::notify;
use crate::store::{self, Store};
use crate::text::clip;
use crate::tr;

/// Наибольшая длина названия в подписи: длиннее рамка панели всё равно не покажет.
const TITLE_MAX: usize = 60;

/// Включены ли подписи панелей (`DISP_PANE_LABEL=1`).
pub fn enabled(settings: &Settings) -> bool {
    settings.get("DISP_PANE_LABEL") == Some("1")
}

/// Сессия zellij и номер панели из места вида `zellij:сессия#панель`.
pub fn target(place: &str) -> Option<(&str, &str)> {
    let (session, pane) = place.strip_prefix("zellij:")?.rsplit_once('#')?;
    let known =
        !session.is_empty() && !pane.is_empty() && pane.chars().all(|ch| ch.is_ascii_digit());
    known.then_some((session, pane))
}

/// Подпись панели номер `pane` для сессии: номер и название, а без названия — имя задачи.
pub fn label(pane: &str, session: &Session) -> String {
    let title = if session.title.is_empty() {
        session.label()
    } else {
        clip(&session.title, TITLE_MAX)
    };
    format!("#{pane} {title}").trim_end().to_string()
}

/// Похож ли заголовок панели на подпись диспетчера: решётка, номер и пробел либо конец.
/// Такой заголовок нельзя принимать за название, которое придумал агент.
pub fn is_label(title: &str) -> bool {
    let Some(rest) = title.strip_prefix('#') else {
        return false;
    };
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && matches!(rest[digits..].chars().next(), None | Some(' '))
}

/// Ставит подпись на панель, где идёт сессия. Если сессия не в zellij, ничего не делает.
///
/// С `wait` команда zellij выполняется до конца: так подписывают команды и панель.
/// Без `wait` она запускается и остаётся сама по себе: хук не должен её ждать.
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

/// Снимает подпись с панели: в заголовок возвращается то, что ставит программа.
pub fn clear(place: &str, wait: bool) {
    let Some((zellij, pane)) = target(place) else {
        return;
    };
    run(
        action(zellij).args(["undo-rename-pane", "-p", &format!("terminal_{pane}")]),
        wait,
    );
}

/// Заголовки терминальных панелей сессии zellij по номерам панелей. Пусто, если zellij
/// не ответил.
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

/// Снимает подписи диспетчера со всех панелей сессии zellij. Возвращает, сколько снято.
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

/// Команда `zellij action` для сессии zellij, где идёт сессия агента, и номер её панели.
/// `Err` — с текстом для человека, почему до панели не добраться.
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
        // Про несуществующую сессию zellij сообщает текстом, а код возврата оставляет нулевым.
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

/// Переводит фокус zellij в панель, где идёт сессия. Возвращает сообщение для человека:
/// `Ok` — что сделано, `Err` — почему перейти нельзя.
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
/// it, so after the pane the record is read once more and must still show that question
/// in the same place.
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
        let Some(again) = store::read_session(path) else {
            return Err(gone());
        };
        if again.place != session.place {
            let place = &session.place;
            return Err(tr!(
                "pane {place} does not show this agy session now",
                "панель {place} сейчас показывает не эту сессию agy",
                "панель {place} зараз показує не цю сесію agy"
            ));
        }
        crate::agents::agy_record_shows(&again, shown)?;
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

/// Команда `zellij --session <сессия> action`.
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
        // Без названия — задача с веткой, как в таблице.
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
