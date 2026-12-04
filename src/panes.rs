//! Подписи панелей zellij: номер панели и название сессии в заголовке панели.
//!
//! Номера панелей в zellij идут в порядке создания, а не по расположению, поэтому
//! по строке таблицы (`zellij:dev#4`) панель глазами не найти. Подпись ставит этот же
//! номер на саму панель: `#4 Название сессии`. Имя панели заменяет заголовок, который
//! ставит программа; после `undo-rename-pane` заголовок программы возвращается.

use std::collections::HashMap;
use std::env;
use std::process::Command;

use serde_json::Value;

use crate::config::{Settings, env_nonempty};
use crate::detect::run_with_timeout;
use crate::model::{Session, Status};
use crate::notify;
use crate::store::Store;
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

/// Brings the label of the pane at `place` in line with the sessions recorded in it.
///
/// The hook and the sweep do not rename or unlabel a pane themselves: each asks for this,
/// and it runs under the lock of the labels, reading the sessions and the title afresh.
/// Changes of one pane thus happen in turn, each from the state of the moment, and the
/// last one sees the last state: a late request of a closed session cannot put its label
/// back, and closing one late cannot take the label of the session that has come since.
///
/// The pane goes to the session heard from last in it ([`owner`]). Without one, the label
/// comes off, but only while the pane shows the label of one of its sessions: a title set
/// by hand or by the program stays. When the lock cannot be had, nothing is done.
pub fn sync(store: &Store, place: &str) {
    let Some((zellij, pane)) = target(place) else {
        return;
    };
    let Some(_lock) = store.labels_lock() else {
        return;
    };
    let all = store.all();
    let here: Vec<&Session> = all
        .iter()
        .map(|(_, session)| session)
        .filter(|session| session.place == place)
        .collect();
    if let Some(session) = owner(&here) {
        apply(session, true);
        return;
    }
    let titles = titles(zellij);
    if titles
        .get(pane)
        .is_some_and(|title| here.iter().any(|session| &label(pane, session) == title))
    {
        clear(place, true);
    }
}

/// Runs [`sync`] for the pane at `place` in a process of its own, so that the hook does
/// not wait for zellij.
pub fn spawn_sync(place: &str) {
    if target(place).is_none() {
        return;
    }
    let Ok(program) = env::current_exe() else {
        return;
    };
    notify::spawn(Command::new(program).args(["pane-sync", place]), None);
}

/// The session a pane belongs to, of the sessions recorded in it: the one heard from last
/// (`updated`; on a tie an open one), if it is open and not accepted. A session closed or
/// accepted last leaves the pane to nobody.
pub fn owner<'a>(sessions: &[&'a Session]) -> Option<&'a Session> {
    let open = |session: &Session| !session.ended && !session.accepted;
    sessions
        .iter()
        .copied()
        .max_by_key(|session| (session.updated, open(session)))
        .filter(|session| open(session))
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

/// Отвечает агенту вариантом по умолчанию: нажимает Enter в его панели zellij.
///
/// Когда агент спрашивает разрешение, у Claude Code и Codex подсвечен первый вариант,
/// «да», и Enter выбирает его. Нажимать можно только пока агент ждёт: иначе Enter ушёл бы
/// в поле ввода и отправил то, что там набрано. Поэтому вызывающий передаёт только что
/// перечитанную запись сессии.
pub fn approve(session: &Session) -> Result<String, String> {
    if session.status != Status::Waiting || session.ended {
        return Err(tr!(
            "the agent is not asking anything now",
            "агент сейчас ничего не спрашивает",
            "агент зараз нічого не питає"
        ));
    }
    let (mut command, _zellij, pane) = pane_action(session)?;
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

    #[test]
    fn a_pane_belongs_to_the_open_session_heard_from_last() {
        let at = |sid: &str, updated: i64, ended: bool, accepted: bool| Session {
            session_id: sid.to_string(),
            updated,
            ended,
            accepted,
            ..Session::default()
        };
        let id = |found: Option<&Session>| found.map(|session| session.session_id.clone());
        let exited = at("old", 100, true, false);
        let newer = at("new", 110, false, false);
        // A session closed late keeps its last sign of life: the new one owns the pane.
        assert_eq!(id(owner(&[&exited, &newer])), Some("new".to_string()));
        // A session left open long ago does not take the pane from one closed since.
        let stale = at("stale", 50, false, false);
        let closed = at("closed", 120, true, false);
        assert_eq!(id(owner(&[&stale, &closed])), None);
        // Accepted last: nobody's.
        let accepted = at("ok", 130, false, true);
        assert_eq!(id(owner(&[&newer, &accepted])), None);
        // On a tie the open one wins.
        let tie = at("tie", 110, true, false);
        assert_eq!(id(owner(&[&tie, &newer])), Some("new".to_string()));
        assert_eq!(id(owner(&[])), None);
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
