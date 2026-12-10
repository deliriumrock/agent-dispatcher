//! What the icon shows: colour, number and menu items. It is computed from the board rows
//! and knows nothing about the tray, so plain tests check it.

use std::path::PathBuf;

use disp::board::{Counts, Row, or_question};
use disp::model::{Status, View};
use disp::panes;
use disp::text::{clip, oneline};
use disp::{t, tr};

/// How many sessions of one group the menu shows; the rest become a line "N more".
const ENTRIES_MAX: usize = 10;
/// How many characters of a session title fit in a menu item.
const TITLE_MAX: usize = 48;

/// How urgent: decides the look of the icon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    /// A turn failed or the agent of a session is gone: something broke and waits for
    /// you to sort it out.
    Alarm,
    /// Someone waits for you: for an answer or a permission, or an agent hangs.
    Attention,
    /// Sessions are working; no human is needed.
    Busy,
    /// Nothing is working; finished sessions remain whose result has not been removed yet.
    Done,
    /// Neither working nor finished ones: there are no open sessions, or they are idle.
    #[default]
    Calm,
}

/// What a menu item does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Answer “yes” to a waiting agent: Enter in its pane. `question` is the question the
    /// menu showed (`Session::shown_question`: its number and key): a click that comes
    /// after the menu was rebuilt for another question, or for the same one asked anew,
    /// still answers only the one it showed.
    Approve { key: String, question: String },
    /// Move the zellij focus to the session's pane.
    Focus(String),
    /// Remove the session from the list: the result has been seen.
    Remove(String),
    /// Open the graphical shell.
    Open,
    /// Remove the icon.
    Quit,
}

impl Action {
    /// The menu item id: the kind of action and the session key.
    pub fn id(&self) -> String {
        match self {
            Action::Approve { key, question } => format!("approve:{question}:{key}"),
            Action::Focus(key) => format!("focus:{key}"),
            Action::Remove(key) => format!("remove:{key}"),
            Action::Open => "open".to_string(),
            Action::Quit => "quit".to_string(),
        }
    }

    /// The action for a menu item id; `None` for ids that are not ours.
    pub fn parse(id: &str) -> Option<Action> {
        match id.split_once(':') {
            Some(("approve", rest)) => {
                let (question, key) = rest.split_once(':')?;
                Some(Action::Approve {
                    key: key.to_string(),
                    question: question.to_string(),
                })
            }
            Some(("focus", key)) => Some(Action::Focus(key.to_string())),
            Some(("remove", key)) => Some(Action::Remove(key.to_string())),
            None if id == "open" => Some(Action::Open),
            None if id == "quit" => Some(Action::Quit),
            _ => None,
        }
    }

    /// The key of the session the action is for.
    pub fn key(&self) -> Option<&str> {
        match self {
            Action::Approve { key, .. } | Action::Focus(key) | Action::Remove(key) => Some(key),
            Action::Open | Action::Quit => None,
        }
    }
}

/// A session in the menu: a submenu with information and buttons.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The session key (`Row::key`).
    pub key: String,
    /// The session file: an action rereads it before doing anything.
    pub path: PathBuf,
    /// The submenu title: status mark, task, agent and title.
    pub text: String,
    /// Inactive information lines: the status with its detail, the place.
    pub info: Vec<String>,
    /// Buttons: label and action.
    pub actions: Vec<(String, Action)>,
}

/// A group of sessions in the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    /// The group title with the number of sessions in it.
    pub title: String,
    /// The first sessions of the group.
    pub entries: Vec<Entry>,
    /// How many sessions of the group did not fit.
    pub more: usize,
}

/// Everything the icon shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tray {
    /// The icon colour.
    pub level: Level,
    /// The number on the icon: how many sessions are in the group that set the colour
    /// (waiting, working, done or idle); 0 means no open sessions, and the icon has no number.
    pub count: usize,
    /// The summary: the first menu line and the icon tooltip.
    pub summary: String,
    /// Groups of sessions.
    pub sections: Vec<Section>,
}

impl Tray {
    /// The icon by the rows of the board, already sorted (`Board::visible`).
    ///
    /// The precedence is that of the table and the panel: first those who wait for you,
    /// then the working ones, then the idle ones, and the done ones last. It also picks
    /// the look of the icon: done sessions paint it only when nothing else goes on.
    /// Among those who wait for you, a failed turn or a closed agent paints it red, as
    /// `disp watch` paints such rows, ahead of questions. The number on the icon is the
    /// number of sessions in the group that painted it; quiet sessions count with the
    /// working ones, as in the menu. `now` is the moment of the board: by it the time the
    /// agents have worked is counted.
    pub fn from_rows(rows: &[Row], now: i64) -> Tray {
        let counts = Counts::of(rows);
        let idle = rows.iter().filter(|row| row.view == View::Idle).count();
        let working = counts.working + counts.quiet;
        let broken = rows
            .iter()
            .filter(|row| matches!(row.view, View::Err | View::Lost))
            .count();
        let (level, count) = if broken > 0 {
            (Level::Alarm, broken)
        } else if counts.attention > 0 {
            (Level::Attention, counts.attention)
        } else if working > 0 {
            (Level::Busy, working)
        } else if counts.done > 0 {
            (Level::Done, counts.done)
        } else {
            (Level::Calm, idle)
        };
        let summary = if rows.is_empty() {
            tr!("No open sessions", "Незакрытых сессий нет", "Незакритих сесій немає")
        } else {
            counts.line_with_idle(idle)
        };
        let groups: [(&str, &[View]); 4] = [
            (
                t!("Waiting for you", "Ждут тебя", "Чекають на тебе"),
                &[View::Wait, View::Err, View::Lost, View::Stuck],
            ),
            (
                t!("Working", "Работают", "Працюють"),
                &[View::Work, View::Background, View::Quiet],
            ),
            (t!("Idle", "Простой", "Простій"), &[View::Idle]),
            (t!("Done", "Готово", "Готово"), &[View::Done]),
        ];
        let sections = groups
            .into_iter()
            .filter_map(|(title, views)| section(title, rows, views, now))
            .collect();
        Tray {
            level,
            count,
            summary,
            sections,
        }
    }

    /// A menu session by its key.
    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.sections
            .iter()
            .flat_map(|section| &section.entries)
            .find(|entry| entry.key == key)
    }
}

/// A group of the rows with views `views`; `None` if there are no such rows.
fn section(title: &str, rows: &[Row], views: &[View], now: i64) -> Option<Section> {
    let members: Vec<&Row> = rows.iter().filter(|row| views.contains(&row.view)).collect();
    if members.is_empty() {
        return None;
    }
    Some(Section {
        title: format!("{title}: {}", members.len()),
        entries: members
            .iter()
            .take(ENTRIES_MAX)
            .map(|row| entry(row, now))
            .collect(),
        more: members.len().saturating_sub(ENTRIES_MAX),
    })
}

/// The menu item of one session: its submenu has the status, the place and the working agents.
fn entry(row: &Row, now: i64) -> Entry {
    let s = &row.session;
    let mark = row.view.label().chars().next().unwrap_or(' ');
    let mut text = format!("{mark} {} · {}", or_question(&s.label()), or_question(&s.agent));
    let name = [Some(&s.title), s.last_prompt.as_ref()]
        .into_iter()
        .flatten()
        .map(|text| oneline(text))
        .find(|text| !text.is_empty());
    if let Some(name) = name {
        text.push_str(&format!(" — {}", clip(&name, TITLE_MAX)));
    }

    let status = [row.view.label(), row.note.as_deref().unwrap_or_default(), &s.detail]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let mut info = vec![status, row.place().to_string()];
    info.extend(
        row.agent_lines(now)
            .into_iter()
            .map(|agent| format!("└ {agent}")),
    );

    let key = row.key();
    let mut actions = Vec::new();
    if s.status == Status::Waiting && !s.ended {
        let label = tr!("Answer “yes”", "Ответить «да»", "Відповісти «так»");
        let question = s.shown_question();
        actions.push((
            label,
            Action::Approve {
                key: key.clone(),
                question,
            },
        ));
    }
    if !s.ended && panes::target(&s.place).is_some() {
        let label = tr!("Go to the pane", "Перейти к панели", "Перейти до панелі");
        actions.push((label, Action::Focus(key.clone())));
    }
    if !row.is_active() && !s.accepted {
        let label = tr!("Remove from the list", "Убрать из списка", "Прибрати зі списку");
        actions.push((label, Action::Remove(key.clone())));
    }
    Entry {
        key,
        path: row.path.clone(),
        text,
        info,
        actions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use disp::model::Session;
    use std::path::Path;

    const NOW: i64 = 1_800_000_000;

    fn row(sid: &str, status: Status, place: &str, title: &str) -> Row {
        // The test expectations are written in Russian.
        disp::i18n::set(disp::i18n::Lang::Ru);
        let session = Session {
            agent: "claude".to_string(),
            session_id: sid.to_string(),
            task: "site-31".to_string(),
            place: place.to_string(),
            status,
            title: title.to_string(),
            updated: NOW - 60,
            ..Session::default()
        };
        Row::new(PathBuf::from(format!("/s/claude-{sid}.json")), session, NOW, 30)
    }

    fn labels(entry: &Entry) -> Vec<&str> {
        entry.actions.iter().map(|(label, _)| label.as_str()).collect()
    }

    #[test]
    fn empty_board_is_calm() {
        disp::i18n::set(disp::i18n::Lang::Ru);
        let tray = Tray::from_rows(&[], NOW);
        assert_eq!(tray.level, Level::Calm);
        assert_eq!(tray.count, 0);
        assert_eq!(tray.summary, "Незакрытых сессий нет");
        assert!(tray.sections.is_empty());
    }

    #[test]
    fn running_agents_are_listed_in_the_submenu() {
        use disp::model::SubAgent;
        let mut working = row("d4", Status::Working, "zellij:dev#4", "Генератор обоев");
        working.session.agents = vec![
            SubAgent {
                id: "a1".to_string(),
                kind: "general-purpose".to_string(),
                what: "Survey wiki".to_string(),
                background: true,
                running: true,
                started: NOW - 420,
                updated: NOW - 5,
                transcript: None,
            },
            SubAgent {
                id: "a2".to_string(),
                kind: "Explore".to_string(),
                running: false,
                started: NOW - 900,
                updated: NOW - 600,
                ..SubAgent::default()
            },
        ];
        let tray = Tray::from_rows(&[working], NOW);
        let entry = &tray.sections[0].entries[0];
        assert_eq!(
            entry.info,
            [
                "● работает",
                "zellij:dev#4",
                "└ ● general-purpose: Survey wiki · 7м"
            ]
        );
    }

    #[test]
    fn waiting_beats_done_and_is_counted() {
        let mut lost = row("c3", Status::Working, "zellij:dev#5", "Сборка");
        lost.session.ended = true;
        lost.view = View::Lost;
        let rows = [
            row("a1", Status::Waiting, "zellij:dev#4", "Починить импорт"),
            lost,
            row("b2", Status::Done, "zellij:dev#3", "Отчёт"),
            row("d4", Status::Working, "vscode", "Тесты"),
        ];
        let tray = Tray::from_rows(&rows, NOW);
        // The closed agent paints the icon red and alone is counted on it; the menu
        // lists both sessions that wait for you.
        assert_eq!((tray.level, tray.count), (Level::Alarm, 1));
        let titles: Vec<&str> = tray.sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Ждут тебя: 2", "Работают: 1", "Готово: 1"]);
        let calm = [rows[0].clone(), rows[2].clone(), rows[3].clone()];
        let asking = Tray::from_rows(&calm, NOW);
        assert_eq!((asking.level, asking.count), (Level::Attention, 1));
        let mut failed = row("e5", Status::Error, "zellij:dev#6", "Ревью");
        failed.view = View::Err;
        let broken = Tray::from_rows(&[rows[0].clone(), failed], NOW);
        assert_eq!((broken.level, broken.count), (Level::Alarm, 1));

        let waiting = &tray.sections[0].entries[0];
        assert_eq!(waiting.text, "! site-31 · claude — Починить импорт");
        assert_eq!(waiting.info, ["! ЖДЁТ", "zellij:dev#4"]);
        // A waiting session cannot be removed: it is still going.
        assert_eq!(labels(waiting), ["Ответить «да»", "Перейти к панели"]);
        // A closed one: there is nowhere to go to, but it can be removed.
        let lost = &tray.sections[0].entries[1];
        assert_eq!(lost.info, ["x ПРЕРВАНА", "закрыта"]);
        assert_eq!(labels(lost), ["Убрать из списка"]);
        // A working one outside zellij: no buttons, only information.
        assert!(tray.sections[1].entries[0].actions.is_empty());
        assert_eq!(labels(&tray.sections[2].entries[0]), ["Перейти к панели", "Убрать из списка"]);
    }

    #[test]
    fn working_outranks_idle_and_done() {
        let rows = [
            row("a1", Status::Done, "zellij:dev#4", ""),
            row("b2", Status::Done, "zellij:dev#3", ""),
            row("c3", Status::Idle, "zellij:dev#5", "Черновик"),
            row("d4", Status::Working, "zellij:dev#2", ""),
        ];
        let tray = Tray::from_rows(&rows, NOW);
        // While something is working, the icon shows how many are working, not how many are done.
        assert_eq!((tray.level, tray.count), (Level::Busy, 1));
        let titles: Vec<&str> = tray.sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Работают: 1", "Простой: 1", "Готово: 2"]);
        // The summary follows the order of the menu and the table; idle comes before done.
        assert_eq!(
            tray.summary,
            "ждут тебя: 0 · работают: 1 · молчат: 0 · простой: 1 · готово: 2"
        );
        // An idle one can be removed: it is not working.
        assert_eq!(labels(&tray.sections[1].entries[0]), ["Перейти к панели", "Убрать из списка"]);
        // Without a title: only the task and the agent.
        assert_eq!(tray.sections[2].entries[0].text, "✓ site-31 · claude");

        let done = Tray::from_rows(&rows[..3], NOW);
        assert_eq!((done.level, done.count), (Level::Done, 2));
        let idle = Tray::from_rows(&rows[2..3], NOW);
        assert_eq!((idle.level, idle.count), (Level::Calm, 1));
        assert_ne!(idle.summary, "Незакрытых сессий нет");
    }

    #[test]
    fn quiet_sessions_count_as_working() {
        let mut quiet = row("q1", Status::Working, "zellij:dev#6", "");
        quiet.session.updated = NOW - 3600;
        quiet.view = View::Quiet;
        let rows = [row("w1", Status::Working, "zellij:dev#2", ""), quiet];
        let tray = Tray::from_rows(&rows, NOW);
        assert_eq!((tray.level, tray.count), (Level::Busy, 2));
        assert_eq!(tray.sections[0].title, "Работают: 2");
    }

    #[test]
    fn long_groups_are_cut() {
        let rows: Vec<Row> = (0..13)
            .map(|n| row(&format!("s{n:02}"), Status::Done, "zellij:dev#1", "x"))
            .collect();
        let tray = Tray::from_rows(&rows, NOW);
        assert_eq!(tray.sections[0].entries.len(), ENTRIES_MAX);
        assert_eq!(tray.sections[0].more, 3);
    }

    #[test]
    fn a_yes_carries_the_question_the_menu_showed() {
        let mut waiting = row("s1", Status::Waiting, "zellij:dev#1", "x");
        waiting.session.question_key = "0f1e2d3c4b5a6978".to_string();
        waiting.session.question_no = 4;
        waiting.session.started = 31000;
        let tray = Tray::from_rows(&[waiting], NOW);
        let approve = tray.sections[0].entries[0]
            .actions
            .iter()
            .find_map(|(_, action)| match action {
                Action::Approve { question, .. } => Some(question.clone()),
                _ => None,
            });
        assert_eq!(approve.as_deref(), Some("31000.4#0f1e2d3c4b5a6978"));
    }

    #[test]
    fn action_ids_round_trip() {
        let actions = [
            Action::Approve {
                key: "claude-0193-ab".to_string(),
                question: String::new(),
            },
            Action::Approve {
                key: "agy-c1".to_string(),
                question: "31000.4#0f1e2d3c4b5a6978".to_string(),
            },
            Action::Focus("codex-x:y".to_string()),
            Action::Remove("gemini-1".to_string()),
            Action::Open,
            Action::Quit,
        ];
        for action in actions {
            assert_eq!(Action::parse(&action.id()), Some(action.clone()));
        }
        assert_eq!(Action::parse("1000"), None);
        assert_eq!(Action::parse("delete:claude-1"), None);
    }

    #[test]
    fn entries_are_found_by_key() {
        let rows = [row("a1", Status::Waiting, "zellij:dev#4", "x")];
        let tray = Tray::from_rows(&rows, NOW);
        let key = rows[0].key();
        let path = tray.entry(&key).map(|entry| entry.path.as_path());
        assert_eq!(path, Some(Path::new("/s/claude-a1.json")));
        assert!(tray.entry("claude-zz").is_none());
    }
}
