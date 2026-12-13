//! Panel state and key handling. There is neither a terminal nor files here:
//! a key turns into a [`Command`], and the panel loop runs it.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::board::{self, Counts, Row, Sort};
use crate::model::View;
use crate::store::JournalEvent;
use crate::text::latin_key;
use crate::timeline::{History, Segment, Window};
use crate::{t, tr};

/// How many seconds a message about the result of an action stays in the bottom line.
const NOTICE_SEC: i64 = 5;
/// The longest title that can be typed in the panel.
const TITLE_MAX: usize = 200;
/// The lengths the timeline window can have, in seconds: from half an hour to a day.
const SPANS: [i64; 6] = [1_800, 3_600, 10_800, 21_600, 43_200, 86_400];
/// The timeline window at start: three hours.
const SPAN_DEFAULT: i64 = 10_800;
/// How long after a key the selection stays where you put it, though a session has come
/// to need you meanwhile ([`App::follow_alarms`]): a key meant for one row must not land
/// on another that took the selection just before it.
const KEY_PAUSE: Duration = Duration::from_secs(3);

/// The timeline of one row: where it is on the screen and what is on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneBox {
    /// The column of the left edge of the timeline.
    pub x: u16,
    /// The screen row.
    pub y: u16,
    /// The width of the timeline in character cells.
    pub cells: u16,
    /// The state segments.
    pub segments: Vec<Segment>,
    /// The time window that the timeline shows.
    pub window: Window,
    /// The moments of the scale ticks.
    pub ticks: Vec<i64>,
}

/// What is on the screen now and where the keys go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The session table.
    Board,
    /// Typing a title for the selected row.
    Rename {
        /// The typed text.
        input: String,
    },
    /// The question whether to remove from the list a session that is still working or waiting.
    Confirm,
    /// The journal of status changes.
    Journal {
        /// How many entries are scrolled from the newest one.
        scroll: usize,
    },
    /// Help on the keys.
    Help,
}

/// An action that the panel must run on a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Quit.
    Quit,
    /// Answer the agent of the selected session with the default option: press Enter in its pane.
    Approve,
    /// Remove the selected session from the list: the result has been reviewed.
    Accept {
        /// Remove even if the session is still working.
        force: bool,
    },
    /// Return a removed session to the list.
    Unaccept,
    /// Give the selected row a title.
    Rename(String),
    /// Go to the pane where the selected session runs.
    Focus,
    /// Open the journal.
    Journal,
    /// Read the sessions again.
    Reload,
}

/// A message in the bottom line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// The message text.
    pub text: String,
    /// A message about an error or a refusal.
    pub error: bool,
    /// Until what time to show it.
    until: i64,
}

/// The panel state.
#[derive(Debug)]
pub struct App {
    /// The table rows in display order.
    pub rows: Vec<Row>,
    /// The summary for the top line.
    pub counts: Counts,
    /// The time the rows were computed for.
    pub now: i64,
    /// The index of the selected row.
    pub selected: usize,
    /// The first row that gets onto the screen; the drawing keeps track of it.
    pub offset: usize,
    /// How many rows fit on the screen; updated on drawing.
    pub page: usize,
    /// Whether to show accepted sessions and sessions idle for a long time.
    pub show_all: bool,
    /// By which field and in which direction the list is sorted.
    pub sort: Sort,
    /// Whether the details panel is open.
    pub details: bool,
    /// What is on the screen now.
    pub mode: Mode,
    /// The message about the last action.
    pub notice: Option<Notice>,
    /// The journal entries, from old to new; read when the journal opens.
    pub journal: Vec<JournalEvent>,
    /// Whether to show a timeline instead of the "WHAT" column.
    pub timeline: bool,
    /// The length of the timeline window in seconds.
    pub span: i64,
    /// The status changes from the journal that the timelines are built from.
    pub history: History,
    /// The width of a character cell in pixels if the timelines are drawn as images; otherwise
    /// they are drawn in characters.
    pub cell_px: Option<u16>,
    /// The offset of local time from UTC in seconds: for the scale labels.
    pub utc_offset: i64,
    /// The timelines for which room for images was left at the last drawing.
    pub lanes: Vec<LaneBox>,
    /// The key of the selected row: the selection follows the session, not the row index.
    selected_key: Option<String>,
    /// The keys of the rows in alarm that you have been shown ([`App::follow_alarms`]),
    /// while they stay in alarm: those the list drew after one took the selection, that
    /// one included.
    alarmed: HashSet<String>,
    /// Whether the list has not been drawn since a row in alarm took the selection: the
    /// drawing tells which other rows in alarm are on the screen with it
    /// ([`App::list_drawn`]).
    surfacing: bool,
    /// When the last key was pressed.
    key_at: Option<Instant>,
}

impl Default for App {
    fn default() -> Self {
        App {
            rows: Vec::new(),
            counts: Counts::default(),
            now: 0,
            selected: 0,
            offset: 0,
            page: 1,
            show_all: false,
            sort: Sort::default(),
            details: false,
            mode: Mode::Board,
            notice: None,
            journal: Vec::new(),
            timeline: false,
            span: SPAN_DEFAULT,
            history: History::default(),
            cell_px: None,
            utc_offset: 0,
            lanes: Vec::new(),
            selected_key: None,
            alarmed: HashSet::new(),
            surfacing: false,
            key_at: None,
        }
    }
}

impl App {
    /// Replaces the rows with fresh ones. The selection stays on the same session; if that
    /// session is no longer in the list, the selection stays in the same place.
    pub fn set_rows(&mut self, mut rows: Vec<Row>, now: i64) {
        board::sort_rows(&mut rows, self.sort);
        // Accepted rows are visible only in the "all" mode and do not count in the summary.
        self.counts = Counts::of(rows.iter().filter(|row| !row.session.accepted));
        self.rows = rows;
        self.now = now;
        let kept = self
            .selected_key
            .as_ref()
            .and_then(|key| self.rows.iter().position(|row| row.key() == *key));
        self.select(kept.unwrap_or(self.selected));
        self.follow_alarms();
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| now >= notice.until)
        {
            self.notice = None;
        }
    }

    /// Brings the selection to a session that has come to need you: it waits for you, or
    /// its turn failed or broke off ([`in_alarm`]). Scrolled down the list, you would not
    /// see such a row: it stands on top. The selection goes to the first such row in the
    /// order of the list you have not been shown, and the list shows its top again. A row
    /// is shown once each time it comes into alarm, so you can move away from it, and a
    /// row that goes back to work and then waits again takes the selection anew. It counts
    /// as shown once the list has drawn it, with the other rows in alarm the drawing puts
    /// on the screen with it ([`App::list_drawn`]): a terminal too small for the list
    /// shows none of them, and the row keeps the selection until the list is drawn. One
    /// that stays off the screen, under another sort order, takes the selection at the
    /// next refresh.
    ///
    /// The selection moves only in the list, not in the journal or the help, nor while
    /// you type a title or answer whether to remove a session, which act on the selected
    /// row, nor for `KEY_PAUSE` after a key; the row takes it when that is over.
    fn follow_alarms(&mut self) {
        let alarms: Vec<String> = self
            .rows
            .iter()
            .filter(|row| in_alarm(row))
            .map(Row::key)
            .collect();
        self.alarmed.retain(|key| alarms.contains(key));
        let busy =
            self.mode != Mode::Board || self.key_at.is_some_and(|at| at.elapsed() < KEY_PAUSE);
        if busy {
            return;
        }
        let Some(first) = alarms.iter().find(|key| !self.alarmed.contains(*key)) else {
            return;
        };
        if let Some(index) = self.rows.iter().position(|row| row.key() == *first) {
            self.select(index);
            self.offset = 0;
        }
        self.surfacing = true;
    }

    /// Called by the drawing of the list, once the rows from `App::offset` to
    /// `App::page` are on the screen: after a row in alarm took the selection, the rows in
    /// alarm among them, that one included, count as shown ([`App::follow_alarms`]).
    pub fn list_drawn(&mut self) {
        if !std::mem::take(&mut self.surfacing) {
            return;
        }
        let shown: Vec<String> = self
            .rows
            .iter()
            .skip(self.offset)
            .take(self.page)
            .filter(|row| in_alarm(row))
            .map(Row::key)
            .collect();
        self.alarmed.extend(shown);
    }

    /// The selected row.
    pub fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected)
    }

    /// Shows a message in the bottom line.
    pub fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some(Notice {
            text: text.into(),
            error,
            until: self.now + NOTICE_SEC,
        });
    }

    /// Handles a key: changes the state and returns an action if one is needed.
    pub fn on_key(&mut self, key: KeyEvent) -> Option<Command> {
        self.key_at = Some(Instant::now());
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('c' | 'с')) {
            return Some(Command::Quit);
        }
        match self.mode.clone() {
            Mode::Board => self.board_key(key.code),
            Mode::Rename { input } => self.rename_key(key.code, ctrl, input),
            Mode::Confirm => {
                self.mode = Mode::Board;
                if matches!(key.code, KeyCode::Char('y' | 'Y' | 'н' | 'Н' | 'д' | 'Д')) {
                    return Some(Command::Accept { force: true });
                }
                self.notify(t!("not removed", "не убрано", "не прибрано"), false);
                None
            }
            Mode::Journal { scroll } => {
                self.journal_key(key.code, scroll);
                None
            }
            Mode::Help => {
                self.mode = Mode::Board;
                None
            }
        }
    }

    fn board_key(&mut self, code: KeyCode) -> Option<Command> {
        self.notice = None;
        let code = match code {
            KeyCode::Char(ch) => KeyCode::Char(latin_key(ch)),
            other => other,
        };
        match code {
            KeyCode::Char('q') => return Some(Command::Quit),
            KeyCode::Esc => self.details = false,
            KeyCode::Up | KeyCode::Char('k') => self.select(self.selected.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.select(self.selected + 1),
            KeyCode::PageUp => self.select(self.selected.saturating_sub(self.page.max(1))),
            KeyCode::PageDown => self.select(self.selected + self.page.max(1)),
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select(usize::MAX),
            KeyCode::Enter | KeyCode::Char('d') => self.details = !self.details,
            KeyCode::Char('a') => return self.approve_key(),
            KeyCode::Char('x') => return self.accept_key(),
            KeyCode::Char('u') => {
                let accepted = self.selected_row().is_some_and(|row| row.session.accepted);
                return accepted.then_some(Command::Unaccept);
            }
            KeyCode::Char('g') => return self.selected_row().map(|_| Command::Focus),
            KeyCode::Char('n') => {
                if self.selected_row().is_some() {
                    self.mode = Mode::Rename {
                        input: String::new(),
                    };
                }
            }
            KeyCode::Char('l') => return Some(Command::Journal),
            KeyCode::Tab | KeyCode::Char('A') => {
                self.show_all = !self.show_all;
                return Some(Command::Reload);
            }
            KeyCode::Char('r') => return Some(Command::Reload),
            KeyCode::Char('s') => {
                self.sort.key = self.sort.key.next();
                self.sort.reversed = false;
                self.resort();
            }
            KeyCode::Char('S') => {
                self.sort.reversed = !self.sort.reversed;
                self.resort();
            }
            KeyCode::Char('t') => {
                self.timeline = !self.timeline;
                // The panel loop reads the journal for the timeline when it reads the sessions
                // again.
                return Some(Command::Reload);
            }
            KeyCode::Char('+' | '=') => self.zoom(-1),
            KeyCode::Char('-' | '_') => self.zoom(1),
            KeyCode::Char('?' | 'h') | KeyCode::F(1) => self.mode = Mode::Help,
            _ => {}
        }
        None
    }

    /// The key that answers the agent: only for a row where the agent waits for a person.
    fn approve_key(&mut self) -> Option<Command> {
        let row = self.selected_row()?;
        if row.view != View::Wait {
            self.notify(
                t!(
                    "the agent is not asking anything now",
                    "агент сейчас ничего не спрашивает",
                    "агент зараз нічого не питає"
                ),
                true,
            );
            return None;
        }
        Some(Command::Approve)
    }

    /// The "remove" key: brings a removed row back, and asks first about a working one.
    fn accept_key(&mut self) -> Option<Command> {
        let row = self.selected_row()?;
        if row.session.accepted {
            return Some(Command::Unaccept);
        }
        if row.is_active() {
            self.mode = Mode::Confirm;
            return None;
        }
        Some(Command::Accept { force: false })
    }

    fn rename_key(&mut self, code: KeyCode, ctrl: bool, mut input: String) -> Option<Command> {
        match code {
            KeyCode::Esc => {
                self.mode = Mode::Board;
                return None;
            }
            KeyCode::Enter => {
                self.mode = Mode::Board;
                let title = input.trim();
                return (!title.is_empty()).then(|| Command::Rename(title.to_string()));
            }
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char('u' | 'г') if ctrl => input.clear(),
            KeyCode::Char('w' | 'ц') if ctrl => {
                let kept = input.trim_end().rfind(' ').map_or(0, |at| at + 1);
                input.truncate(kept);
            }
            KeyCode::Char(ch) if !ctrl && input.chars().count() < TITLE_MAX => input.push(ch),
            _ => {}
        }
        self.mode = Mode::Rename { input };
        None
    }

    fn journal_key(&mut self, code: KeyCode, scroll: usize) {
        let code = match code {
            KeyCode::Char(ch) => KeyCode::Char(latin_key(ch)),
            other => other,
        };
        let last = self.journal.len().saturating_sub(1);
        let page = self.page.max(1);
        let scroll = match code {
            KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => scroll + 1,
            KeyCode::PageUp => scroll.saturating_sub(page),
            KeyCode::PageDown | KeyCode::Char(' ') => scroll + page,
            KeyCode::Home => 0,
            KeyCode::End => last,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('l' | 'q') => {
                self.mode = Mode::Board;
                return;
            }
            _ => scroll,
        };
        self.mode = Mode::Journal {
            scroll: scroll.min(last),
        };
    }

    /// Sorts the rows again by the current field. The selection stays on the same session.
    fn resort(&mut self) {
        let rows = std::mem::take(&mut self.rows);
        self.set_rows(rows, self.now);
        let sort = self.sort.label();
        self.notify(
            tr!("sort: {sort}", "сортировка: {sort}", "сортування: {sort}"),
            false,
        );
    }

    /// Changes the length of the timeline window by `steps` steps: below zero is closer, above
    /// zero is farther.
    fn zoom(&mut self, steps: isize) {
        if !self.timeline {
            return;
        }
        let at = SPANS
            .iter()
            .position(|span| *span == self.span)
            .unwrap_or(2);
        let next = at.saturating_add_signed(steps).min(SPANS.len() - 1);
        self.span = SPANS[next];
    }

    /// Puts the selection on row `index` (or on the last one if there are fewer rows).
    fn select(&mut self, index: usize) {
        self.selected = index.min(self.rows.len().saturating_sub(1));
        self.selected_key = self.selected_row().map(Row::key);
    }
}

/// Whether `row` is in alarm: a session in the list whose agent waits for you, or whose
/// turn failed or broke off. The panel fills such a row yellow or red.
fn in_alarm(row: &Row) -> bool {
    !row.session.accepted && matches!(row.view, View::Wait | View::Err | View::Lost)
}

#[cfg(test)]
pub mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::board::SortKey;
    use crate::model::{Session, Status};

    /// A board row for tests: session `agent` with task `task` in status `status`.
    pub fn row(agent: &str, task: &str, status: Status, updated: i64) -> Row {
        let session = Session {
            agent: agent.to_string(),
            session_id: format!("0000-{task}"),
            task: task.to_string(),
            title: format!("Задача {task}"),
            place: "zellij:dev#3".to_string(),
            status,
            updated,
            ..Session::default()
        };
        Row::new(
            PathBuf::from(format!("/nonexistent/{task}.json")),
            session,
            1000,
            30,
        )
    }

    fn app() -> App {
        let mut app = App::default();
        app.set_rows(
            vec![
                row("claude", "wait", Status::Waiting, 900),
                row("codex", "done", Status::Done, 800),
                row("claude", "work", Status::Working, 990),
            ],
            1000,
        );
        app
    }

    fn press(app: &mut App, code: KeyCode) -> Option<Command> {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn selection_moves_and_stops_at_the_edges() {
        let mut app = app();
        assert_eq!(press(&mut app, KeyCode::Up), None);
        assert_eq!(app.selected, 0);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('о'));
        assert_eq!(app.selected, 2);
        press(&mut app, KeyCode::Home);
        assert_eq!(app.selected, 0);
        press(&mut app, KeyCode::End);
        assert_eq!(app.selected, 2);
    }

    #[test]
    fn selection_follows_the_session_when_rows_reorder() {
        let mut app = app();
        press(&mut app, KeyCode::Down);
        assert_eq!(
            app.selected_row().map(|row| row.session.task.as_str()),
            Some("work")
        );
        // The working session finished its turn and went to the end of the list: the selection
        // followed it.
        app.set_rows(
            vec![
                row("claude", "work", Status::Done, 995),
                row("claude", "wait", Status::Waiting, 900),
                row("codex", "done", Status::Done, 800),
            ],
            1001,
        );
        assert_eq!(app.selected, 2);
        assert_eq!(
            app.selected_row().map(|row| row.session.task.as_str()),
            Some("work")
        );
        // The session was accepted elsewhere: the selection stays at the same position.
        app.set_rows(vec![row("claude", "wait", Status::Waiting, 900)], 1002);
        assert_eq!(app.selected, 0);
        app.set_rows(Vec::new(), 1003);
        assert_eq!(app.selected_row().map(Row::key), None);
        assert_eq!(press(&mut app, KeyCode::Char('a')), None);
        assert_eq!(press(&mut app, KeyCode::Char('g')), None);
    }

    #[test]
    fn finished_session_is_removed_at_once() {
        let mut app = app();
        // The done session is the last in the list.
        press(&mut app, KeyCode::End);
        assert_eq!(
            app.selected_row().map(|row| row.session.task.as_str()),
            Some("done")
        );
        assert_eq!(
            press(&mut app, KeyCode::Char('x')),
            Some(Command::Accept { force: false })
        );
        assert_eq!(app.mode, Mode::Board);
        // Russian keyboard layout: the same key.
        assert_eq!(
            press(&mut app, KeyCode::Char('ч')),
            Some(Command::Accept { force: false })
        );
        // Space does nothing any more: so as not to answer or remove by accident.
        assert_eq!(press(&mut app, KeyCode::Char(' ')), None);
    }

    #[test]
    fn waiting_agent_gets_the_default_answer() {
        let mut app = app();
        // The first row is the waiting one: `a` answers the agent.
        assert_eq!(press(&mut app, KeyCode::Char('a')), Some(Command::Approve));
        assert_eq!(press(&mut app, KeyCode::Char('ф')), Some(Command::Approve));
        // The working row and the done row have nothing to answer.
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Char('a')), None);
        assert_eq!(
            app.notice.as_ref().map(|notice| notice.text.as_str()),
            Some("агент сейчас ничего не спрашивает")
        );
        press(&mut app, KeyCode::End);
        assert_eq!(press(&mut app, KeyCode::Char('a')), None);
    }

    #[test]
    fn active_session_needs_confirmation() {
        let mut app = app();
        assert_eq!(press(&mut app, KeyCode::Char('x')), None);
        assert_eq!(app.mode, Mode::Confirm);
        assert_eq!(press(&mut app, KeyCode::Char('n')), None);
        assert_eq!(app.mode, Mode::Board);
        assert_eq!(
            app.notice.as_ref().map(|notice| notice.text.as_str()),
            Some("не убрано")
        );

        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.mode, Mode::Confirm);
        assert_eq!(
            press(&mut app, KeyCode::Char('y')),
            Some(Command::Accept { force: true })
        );
        assert_eq!(app.mode, Mode::Board);
    }

    #[test]
    fn removed_row_goes_back_to_the_list() {
        let mut app = app();
        app.rows[1].session.accepted = true;
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Char('x')), Some(Command::Unaccept));
        assert_eq!(press(&mut app, KeyCode::Char('u')), Some(Command::Unaccept));
        press(&mut app, KeyCode::Up);
        assert_eq!(press(&mut app, KeyCode::Char('u')), None);
    }

    #[test]
    fn rename_collects_text_until_enter() {
        let mut app = app();
        press(&mut app, KeyCode::Char('n'));
        for ch in "Релиз  q".chars() {
            assert_eq!(press(&mut app, KeyCode::Char(ch)), None);
        }
        press(&mut app, KeyCode::Backspace);
        assert_eq!(
            app.mode,
            Mode::Rename {
                input: "Релиз  ".to_string()
            }
        );
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Rename("Релиз".to_string()))
        );
        assert_eq!(app.mode, Mode::Board);

        press(&mut app, KeyCode::Char('т'));
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert_eq!(app.mode, Mode::Board);
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(press(&mut app, KeyCode::Enter), None);
    }

    #[test]
    fn rename_edits_by_word_and_line() {
        let mut app = app();
        press(&mut app, KeyCode::Char('n'));
        for ch in "первое второе".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        app.on_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(
            app.mode,
            Mode::Rename {
                input: "первое ".to_string()
            }
        );
        app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(
            app.mode,
            Mode::Rename {
                input: String::new()
            }
        );
    }

    /// A list longer than a screen: twelve finished sessions and the session "turn" in
    /// status `status`, which the list sorted by status puts on top.
    fn long_list(status: Status) -> Vec<Row> {
        let mut rows: Vec<Row> = (0..12)
            .map(|n| row("codex", &format!("done{n:02}"), Status::Done, 800 + n))
            .collect();
        rows.push(row("claude", "turn", status, 990));
        rows
    }

    /// The task of the selected row.
    fn chosen(app: &App) -> Option<&str> {
        app.selected_row().map(|row| row.session.task.as_str())
    }

    /// The panel with `long_list(status)`, scrolled down to its last row.
    fn scrolled_down(status: Status, now: i64) -> App {
        let mut app = App::default();
        app.set_rows(long_list(status), now);
        app.select(usize::MAX);
        app.offset = 6;
        app
    }

    /// The list drawn whole, as on a screen that holds it.
    fn drawn(app: &mut App) {
        (app.offset, app.page) = (0, app.rows.len());
        app.list_drawn();
    }

    /// Lets the pause after the last key run out.
    fn pause_over(app: &mut App) {
        app.key_at = app.key_at.and_then(|at| at.checked_sub(KEY_PAUSE));
    }

    #[test]
    fn a_session_that_comes_to_need_you_takes_the_selection() {
        let mut app = scrolled_down(Status::Working, 1000);
        let bottom = chosen(&app).map(str::to_string);
        app.set_rows(long_list(Status::Working), 1001);
        assert_eq!(
            chosen(&app).map(str::to_string),
            bottom,
            "work takes nothing"
        );
        app.set_rows(long_list(Status::Waiting), 1002);
        assert_eq!(chosen(&app), Some("turn"));
        assert_eq!(app.offset, 0, "the list shows its top again");
        drawn(&mut app);

        // You may move away from it: it stays where you put it.
        press(&mut app, KeyCode::End);
        pause_over(&mut app);
        app.set_rows(long_list(Status::Waiting), 1010);
        assert_eq!(chosen(&app).map(str::to_string), bottom);

        // Back at work and waiting again: the new request takes the selection anew.
        app.set_rows(long_list(Status::Working), 1011);
        app.set_rows(long_list(Status::Waiting), 1012);
        assert_eq!(chosen(&app), Some("turn"));

        // So does a turn that failed or broke off.
        for status in [Status::Error, Status::Done] {
            let mut app = scrolled_down(Status::Working, 1000);
            let mut rows = long_list(status);
            if status == Status::Done {
                // A session closed in the middle of a turn: lost.
                let turn = rows.last_mut().expect("the list has rows");
                turn.view = View::Lost;
            }
            app.set_rows(rows, 1001);
            assert_eq!(chosen(&app), Some("turn"), "{status:?}");
        }
    }

    #[test]
    fn a_session_removed_from_the_list_takes_no_selection() {
        let mut app = scrolled_down(Status::Working, 1000);
        let bottom = chosen(&app).map(str::to_string);
        let mut rows = long_list(Status::Waiting);
        rows.last_mut().expect("the list has rows").session.accepted = true;
        app.set_rows(rows, 1001);
        assert_eq!(chosen(&app).map(str::to_string), bottom);
    }

    #[test]
    fn the_selection_waits_while_you_act() {
        // Right after a key the selection stays, whatever second the rows were read in,
        // and moves once the pause is over.
        let mut app = scrolled_down(Status::Working, 1000);
        press(&mut app, KeyCode::Up);
        let mine = chosen(&app).map(str::to_string);
        app.set_rows(long_list(Status::Waiting), 1100);
        assert_eq!(chosen(&app).map(str::to_string), mine);
        pause_over(&mut app);
        app.set_rows(long_list(Status::Waiting), 1100);
        assert_eq!(chosen(&app), Some("turn"));

        // In the journal and the help the list is not on the screen: the row takes the
        // selection back in the list.
        for (key, mode) in [
            (KeyCode::Char('?'), Mode::Help),
            (KeyCode::Char('l'), Mode::Journal { scroll: 0 }),
        ] {
            let mut app = scrolled_down(Status::Working, 1000);
            let bottom = chosen(&app).map(str::to_string);
            if let Some(Command::Journal) = press(&mut app, key) {
                app.mode = Mode::Journal { scroll: 0 };
            }
            assert_eq!(app.mode, mode);
            pause_over(&mut app);
            app.set_rows(long_list(Status::Waiting), 1010);
            assert_eq!(chosen(&app).map(str::to_string), bottom);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.mode, Mode::Board);
            pause_over(&mut app);
            app.set_rows(long_list(Status::Waiting), 1011);
            assert_eq!(chosen(&app), Some("turn"));
        }

        // While a title is typed, and after the pause too, the row it is for keeps the
        // selection; the waiting one takes it after Esc and a pause.
        let mut app = scrolled_down(Status::Working, 1000);
        let bottom = chosen(&app).map(str::to_string);
        press(&mut app, KeyCode::Char('n'));
        app.set_rows(long_list(Status::Waiting), 1010);
        assert!(matches!(app.mode, Mode::Rename { .. }));
        assert_eq!(chosen(&app).map(str::to_string), bottom);
        pause_over(&mut app);
        app.set_rows(long_list(Status::Waiting), 1015);
        assert_eq!(chosen(&app).map(str::to_string), bottom);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Board);
        pause_over(&mut app);
        app.set_rows(long_list(Status::Waiting), 1020);
        assert_eq!(chosen(&app), Some("turn"));

        // The question whether to remove a working session holds it as well.
        let mut app = App::default();
        let mut rows = long_list(Status::Working);
        rows.push(row("codex", "busy", Status::Working, 995));
        app.set_rows(rows.clone(), 1000);
        let busy = app.rows.iter().position(|row| row.session.task == "busy");
        app.select(busy.expect("the working session is listed"));
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.mode, Mode::Confirm);
        let turn = rows
            .iter_mut()
            .find(|row| row.session.task == "turn")
            .expect("the session is listed");
        *turn = row("claude", "turn", Status::Waiting, 999);
        pause_over(&mut app);
        app.set_rows(rows, 1010);
        assert_eq!(chosen(&app), Some("busy"));
    }

    #[test]
    fn a_row_counts_as_shown_once_the_list_draws_it() {
        let mut app = App {
            sort: Sort {
                key: SortKey::Task,
                reversed: false,
            },
            ..App::default()
        };
        app.set_rows(far_apart(Status::Working), 1000);
        app.select(6);
        app.set_rows(far_apart(Status::Waiting), 1001);
        assert_eq!(chosen(&app), Some("aaa"));
        // A terminal too small for the list draws none of it: the row keeps the
        // selection, and the other one waits for its turn.
        for now in 1002..1006 {
            app.set_rows(far_apart(Status::Waiting), now);
            assert_eq!(chosen(&app), Some("aaa"));
        }
        (app.offset, app.page) = (0, 5);
        app.list_drawn();
        app.set_rows(far_apart(Status::Waiting), 1006);
        assert_eq!(chosen(&app), Some("zzz"));
    }

    /// Two sessions that sort on both sides of twelve finished ones, sorted by task.
    fn far_apart(status: Status) -> Vec<Row> {
        let mut rows = long_list(Status::Done);
        rows.pop();
        rows.push(row("claude", "aaa", status, 990));
        rows.push(row("codex", "zzz", status, 991));
        rows
    }

    #[test]
    fn rows_that_come_into_alarm_together_are_each_shown() {
        let sorted = |app: &mut App| {
            app.sort = Sort {
                key: SortKey::Task,
                reversed: false,
            };
        };
        // The screen holds five rows: the other one is off it, and takes the selection
        // at the next refresh.
        let mut app = App::default();
        sorted(&mut app);
        app.set_rows(far_apart(Status::Working), 1000);
        app.select(6);
        app.set_rows(far_apart(Status::Waiting), 1001);
        assert_eq!(chosen(&app), Some("aaa"));
        (app.offset, app.page) = (0, 5);
        app.list_drawn();
        app.set_rows(far_apart(Status::Waiting), 1002);
        assert_eq!(chosen(&app), Some("zzz"));
        (app.offset, app.page) = (9, 5);
        app.list_drawn();
        app.set_rows(far_apart(Status::Waiting), 1003);
        assert_eq!(chosen(&app), Some("zzz"), "both have been shown");

        // A screen that holds both: the first keeps the selection.
        let mut app = App::default();
        sorted(&mut app);
        app.set_rows(far_apart(Status::Working), 1000);
        app.select(6);
        app.set_rows(far_apart(Status::Waiting), 1001);
        (app.offset, app.page) = (0, 14);
        app.list_drawn();
        app.set_rows(far_apart(Status::Waiting), 1002);
        assert_eq!(chosen(&app), Some("aaa"));

        // Two side by side in the middle of the list, on a screen scrolled down to them.
        let middle = |status: Status| {
            let mut rows = long_list(Status::Done);
            rows.pop();
            rows.push(row("claude", "done05a", status, 990));
            rows.push(row("codex", "done05b", status, 991));
            rows
        };
        let mut app = App::default();
        sorted(&mut app);
        app.set_rows(middle(Status::Working), 1000);
        app.select(13);
        app.set_rows(middle(Status::Waiting), 1001);
        assert_eq!(chosen(&app), Some("done05a"));
        (app.offset, app.page) = (4, 5);
        app.list_drawn();
        app.set_rows(middle(Status::Waiting), 1002);
        assert_eq!(chosen(&app), Some("done05a"));
        // Both have been shown: you may go elsewhere.
        press(&mut app, KeyCode::End);
        pause_over(&mut app);
        app.set_rows(middle(Status::Waiting), 1003);
        assert_ne!(chosen(&app), Some("done05a"));
        assert_ne!(chosen(&app), Some("done05b"));

        // A row shown while it was at work takes the selection when it comes into alarm.
        let mut app = App::default();
        sorted(&mut app);
        app.set_rows(far_apart(Status::Working), 1000);
        let mut rows = far_apart(Status::Working);
        rows[0] = row("codex", "done00", Status::Waiting, 800);
        app.set_rows(rows.clone(), 1001);
        assert_eq!(chosen(&app), Some("done00"));
        (app.offset, app.page) = (0, 14);
        app.list_drawn();
        rows[13] = row("codex", "zzz", Status::Waiting, 991);
        app.set_rows(rows, 1002);
        assert_eq!(chosen(&app), Some("zzz"));

        // A drawing without a row that took the selection just before shows nothing.
        let mut app = App::default();
        sorted(&mut app);
        app.set_rows(far_apart(Status::Working), 1000);
        (app.offset, app.page) = (0, 14);
        app.list_drawn();
        app.select(6);
        press(&mut app, KeyCode::Down);
        app.set_rows(far_apart(Status::Waiting), 1001);
        (app.offset, app.page) = (0, 14);
        app.list_drawn();
        pause_over(&mut app);
        app.set_rows(far_apart(Status::Waiting), 1002);
        assert_eq!(chosen(&app), Some("aaa"));
    }

    #[test]
    fn quit_and_views() {
        let mut app = app();
        assert_eq!(press(&mut app, KeyCode::Char('q')), Some(Command::Quit));
        assert_eq!(press(&mut app, KeyCode::Char('й')), Some(Command::Quit));
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(Command::Quit)
        );
        assert_eq!(press(&mut app, KeyCode::Tab), Some(Command::Reload));
        assert!(app.show_all);
        press(&mut app, KeyCode::Enter);
        assert!(app.details);
        press(&mut app, KeyCode::Esc);
        assert!(!app.details);
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.mode, Mode::Help);
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.mode, Mode::Board);
        assert_eq!(press(&mut app, KeyCode::Char('g')), Some(Command::Focus));
        assert_eq!(press(&mut app, KeyCode::Char('l')), Some(Command::Journal));
    }

    #[test]
    fn journal_scrolls_within_its_length() {
        let mut app = app();
        app.journal = vec![JournalEvent::default(); 5];
        app.mode = Mode::Journal { scroll: 0 };
        press(&mut app, KeyCode::Up);
        assert_eq!(app.mode, Mode::Journal { scroll: 0 });
        press(&mut app, KeyCode::End);
        assert_eq!(app.mode, Mode::Journal { scroll: 4 });
        press(&mut app, KeyCode::Down);
        assert_eq!(app.mode, Mode::Journal { scroll: 4 });
        press(&mut app, KeyCode::Char('q'));
        assert_eq!(app.mode, Mode::Board);
    }

    #[test]
    fn sort_key_cycles_and_selection_follows_the_session() {
        let mut app = app();
        // By default by status: waiting, working, done.
        let tasks = |app: &App| -> Vec<String> {
            app.rows
                .iter()
                .map(|row| row.session.task.clone())
                .collect()
        };
        assert_eq!(tasks(&app), ["wait", "work", "done"]);
        press(&mut app, KeyCode::Down);
        assert_eq!(
            app.selected_row().map(|row| row.session.task.as_str()),
            Some("work")
        );

        // s: the next field is the agent (claude, claude, codex).
        assert_eq!(press(&mut app, KeyCode::Char('s')), None);
        assert_eq!(app.sort.key, SortKey::Agent);
        assert_eq!(tasks(&app), ["wait", "work", "done"]);
        assert_eq!(
            app.notice.as_ref().map(|notice| notice.text.as_str()),
            Some("сортировка: агент ▲")
        );
        // S: reverse order; the selection stayed on the same session.
        press(&mut app, KeyCode::Char('S'));
        assert_eq!(tasks(&app), ["done", "work", "wait"]);
        assert_eq!(
            app.selected_row().map(|row| row.session.task.as_str()),
            Some("work")
        );
        // The next field resets the direction; the Russian layout works the same.
        press(&mut app, KeyCode::Char('ы'));
        assert_eq!(
            app.sort,
            Sort {
                key: SortKey::Task,
                reversed: false
            }
        );
        assert_eq!(tasks(&app), ["done", "wait", "work"]);
        for _ in 0..3 {
            press(&mut app, KeyCode::Char('s'));
        }
        assert_eq!(app.sort.key, SortKey::Status);
        // New data comes already in the chosen order.
        app.sort.key = SortKey::Age;
        app.set_rows(
            vec![
                row("claude", "old", Status::Working, 100),
                row("claude", "new", Status::Done, 990),
            ],
            1000,
        );
        assert_eq!(tasks(&app), ["new", "old"]);
    }

    #[test]
    fn timeline_toggles_and_zooms() {
        let mut app = app();
        press(&mut app, KeyCode::Char('+'));
        assert_eq!(app.span, 10_800, "без ленты масштаб не меняется");
        assert_eq!(press(&mut app, KeyCode::Char('t')), Some(Command::Reload));
        assert!(app.timeline);
        press(&mut app, KeyCode::Char('+'));
        assert_eq!(app.span, 3_600);
        press(&mut app, KeyCode::Char('='));
        press(&mut app, KeyCode::Char('+'));
        assert_eq!(app.span, 1_800, "ближе получаса окна нет");
        for _ in 0..9 {
            press(&mut app, KeyCode::Char('-'));
        }
        assert_eq!(app.span, 86_400, "дальше суток окна нет");
        assert_eq!(press(&mut app, KeyCode::Char('е')), Some(Command::Reload));
        assert!(!app.timeline);
    }

    #[test]
    fn notice_expires() {
        let mut app = app();
        app.notify("убрано: x", false);
        app.set_rows(Vec::new(), 1004);
        assert!(app.notice.is_some());
        app.set_rows(Vec::new(), 1005);
        assert!(app.notice.is_none());
    }
}
