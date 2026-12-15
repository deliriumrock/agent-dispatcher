//! State of the shell: rows, selection, sorting, and the actions on sessions.
//!
//! There is no window here: [`State::view`] turns the state into data for the window,
//! and keys and clicks come in as [`Pressed`] and command names.

use std::time::SystemTime;

use chrono::Local;
use disp::agents;
use disp::board::{self, Accepted, Board, Counts, Row, Sort, Tone, short_place};
use disp::config::{self, Paths};
use disp::observe;
use disp::model::View;
use disp::panes;
use disp::store::{self, Signature, Store};
use disp::text::{age, latin_key};
use disp::timeline::{History, Window, span_label};
use disp::{t, tr};
use slint::{ModelRc, SharedString, VecModel};

use crate::{DetailField, Hint, Pressed, Segment, SessionRow, Tick};

/// The lengths the timeline window can have, in seconds: from half an hour to a day.
const SPANS: [i64; 6] = [1_800, 3_600, 10_800, 21_600, 43_200, 86_400];
/// The timeline window at start: three hours.
const SPAN_DEFAULT: i64 = 10_800;
/// How many seconds a message about the result of an action stays in the bottom bar.
const NOTICE_SEC: i64 = 5;
/// How many of the last journal records go into the timelines.
const HISTORY_LINES: usize = 20_000;
/// How many slots the timeline window is split into: the timeline moves once per slot.
const LANE_SLOTS: usize = 600;
/// How many rows PageUp and PageDown move the selection by.
const PAGE: usize = 8;
/// The window width from which the timelines are shown.
const LANE_FROM_WIDTH: f32 = 620.0;
/// Height of a session row in the list, in logical pixels; matches the window markup.
const ROW_HEIGHT: f32 = 52.0;
/// Height of an agent line under a session, in logical pixels.
const AGENT_LINE: f32 = 18.0;

/// What to do with the window itself after an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing, only show the new state.
    None,
    /// Scroll the list to the selected row.
    Reveal,
    /// Pass input to the name field.
    StartRename,
    /// Close the window.
    Quit,
}

/// A message in the bottom bar.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Notice {
    text: String,
    error: bool,
    until: i64,
}

/// Data for the window.
pub struct ViewData {
    /// Width of the timeline in logical pixels; zero means no timelines.
    pub lane_width: f32,
    /// Rows of the list.
    pub rows: ModelRc<SessionRow>,
    /// Labels of the scale above the timelines.
    pub ticks: ModelRc<Tick>,
    /// Details of the selected session; empty if they are closed.
    pub details: ModelRc<DetailField>,
    /// Key hints.
    pub hints: ModelRc<Hint>,
    /// Counters: waiting for a human, done, working, quiet.
    pub counts: [i32; 4],
    /// The time.
    pub clock: SharedString,
    /// The sorting in words.
    pub sort: SharedString,
    /// Length of the timeline window in words.
    pub span: SharedString,
    /// Whether accepted sessions are shown.
    pub show_all: bool,
    /// Whether the details are open.
    pub details_open: bool,
    /// Index of the selected row.
    pub selected: i32,
    /// Kind of the selected row: the window takes its colour from it.
    pub selected_kind: i32,
    /// Title of the details.
    pub selected_title: SharedString,
    /// Message about the last action.
    pub notice: SharedString,
    /// The message is about an error or a refusal.
    pub notice_error: bool,
    /// Question about accepting a working session; empty if there is no question.
    pub question: SharedString,
    /// Whether a name is being entered.
    pub renaming: bool,
}

/// State of the shell.
pub struct State {
    paths: Paths,
    rows: Vec<Row>,
    now: i64,
    selected: usize,
    selected_key: Option<String>,
    sort: Sort,
    show_all: bool,
    details: bool,
    span: i64,
    history: History,
    seen: Option<(Signature, i64)>,
    history_seen: Option<Option<(SystemTime, u64)>>,
    notice: Option<Notice>,
    confirm: bool,
    renaming: bool,
}

impl State {
    /// The state from the dispatcher files. Also repairs records of earlier versions.
    pub fn new() -> Self {
        board::repair_roots(&Board::load());
        let paths = Paths::from_env();
        // Agents in containers: a background thread writes their changes to the session
        // files, and the window sees them like hook events, without waiting for `docker exec`.
        observe::watch(Store::new(paths.clone()));
        State::empty(paths)
    }

    fn empty(paths: Paths) -> Self {
        State {
            paths,
            rows: Vec::new(),
            now: 0,
            selected: 0,
            selected_key: None,
            sort: Sort::default(),
            show_all: false,
            details: false,
            span: SPAN_DEFAULT,
            history: History::default(),
            seen: None,
            history_seen: None,
            notice: None,
            confirm: false,
            renaming: false,
        }
    }

    /// Rereads the sessions and the journal.
    pub fn reload(&mut self) {
        let board = Board::load();
        let rows = board.visible(self.show_all);
        self.set_rows(rows, board.now);
        // The journal for the timelines is reread only when it has changed.
        let journal = store::file_stamp(&self.paths.events());
        if self.history_seen != Some(journal) {
            self.history = History::from_events(&board::journal(&self.paths, HISTORY_LINES));
            self.history_seen = Some(journal);
        }
        self.seen = Some(self.stamp(config::now()));
    }

    /// Rereads the sessions if their directory changed, the message expired or it is time
    /// to update the ages. Returns whether there was anything to reread.
    pub fn refresh(&mut self) -> bool {
        let now = config::now();
        let expired = self
            .notice
            .as_ref()
            .is_some_and(|notice| now >= notice.until);
        if self.seen.as_ref() == Some(&self.stamp(now)) && !expired {
            return false;
        }
        self.reload();
        true
    }

    /// A fingerprint of what the window shows: the session files and the time at the
    /// precision it is shown with. In a terminal pane every redraw is a whole frame, so
    /// without details the window is updated once a minute, and with them once a second:
    /// they show how many seconds ago the event was.
    fn stamp(&self, now: i64) -> (Signature, i64) {
        let step = if self.details { 1 } else { 60 };
        (
            store::dir_signature(&self.paths.sessions),
            now.div_euclid(step),
        )
    }

    /// Replaces the rows with fresh ones. The selection stays on the same session; if it
    /// is no longer in the list, the selection stays at the same position.
    fn set_rows(&mut self, mut rows: Vec<Row>, now: i64) {
        board::sort_rows(&mut rows, self.sort);
        self.rows = rows;
        self.now = now;
        let kept = self
            .selected_key
            .as_ref()
            .and_then(|key| self.rows.iter().position(|row| row.key() == *key));
        self.select(kept.unwrap_or(self.selected));
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| now >= notice.until)
        {
            self.notice = None;
        }
    }

    /// Selects row `index` (or the last one if there are fewer rows).
    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.rows.len().saturating_sub(1));
        self.selected_key = self.selected_row().map(Row::key);
    }

    fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected)
    }

    /// Shows a message in the bottom bar. Its lifetime counts from the current time: while
    /// idle, the rows are reread once a minute, and their time may lag behind.
    fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some(Notice {
            text: text.into(),
            error,
            until: config::now() + NOTICE_SEC,
        });
    }

    /// Handles a key.
    pub fn key(&mut self, key: Pressed) -> Outcome {
        if self.confirm {
            self.confirm = false;
            if matches!(key, Pressed::Char('y' | 'Y' | 'н' | 'Н' | 'д' | 'Д')) {
                self.accept(true);
            } else {
                self.notify(t!("not removed", "не убрано", "не прибрано"), false);
            }
            return Outcome::None;
        }
        self.notice = None;
        let key = match key {
            Pressed::Char(ch) => Pressed::Char(latin_key(ch)),
            other => other,
        };
        match key {
            Pressed::Char('q') => return Outcome::Quit,
            Pressed::Up | Pressed::Char('k') => self.select(self.selected.saturating_sub(1)),
            Pressed::Down | Pressed::Char('j') => self.select(self.selected + 1),
            Pressed::PageUp => self.select(self.selected.saturating_sub(PAGE)),
            Pressed::PageDown => self.select(self.selected + PAGE),
            Pressed::Home => self.select(0),
            Pressed::End => self.select(usize::MAX),
            Pressed::Enter | Pressed::Char('d') => {
                self.details = !self.details;
            }
            Pressed::Char('a') => return self.command("approve"),
            Pressed::Char('x') => return self.command("remove"),
            Pressed::Char('u') => {
                if self.selected_row().is_some_and(|row| row.session.accepted) {
                    self.unaccept();
                }
            }
            Pressed::Char('g') => return self.command("focus"),
            Pressed::Char('n') => return self.command("rename"),
            Pressed::Char('s') => {
                self.sort.key = self.sort.key.next();
                self.sort.reversed = false;
                self.resort();
            }
            Pressed::Char('S') => {
                self.sort.reversed = !self.sort.reversed;
                self.resort();
            }
            Pressed::Tab | Pressed::Char('A') => {
                self.show_all = !self.show_all;
                self.reload();
            }
            Pressed::Char('+' | '=') => self.zoom(-1),
            Pressed::Char('-' | '_') => self.zoom(1),
            Pressed::Char('r') => self.reload(),
            _ => return Outcome::None,
        }
        Outcome::Reveal
    }

    /// Runs a command on the selected row: `approve` (answer "yes" to the agent),
    /// `remove` (remove from the list), `focus` (go to) or `rename` (name it).
    /// The buttons in the details have the same names.
    pub fn command(&mut self, name: &str) -> Outcome {
        let Some(row) = self.selected_row() else {
            return Outcome::None;
        };
        match name {
            // Enter goes to the agent's pane: decide by the record that was just reread.
            "approve" if row.view != View::Wait => {
                self.notify(
                    t!(
                        "the agent is not asking anything now",
                        "агент сейчас ничего не спрашивает",
                        "агент зараз нічого не питає"
                    ),
                    true,
                );
            }
            "approve" => self.approve(),
            // The key brings a removed row back, and asks first about a working one.
            "remove" if row.session.accepted => self.unaccept(),
            "remove" if row.is_active() => self.confirm = true,
            "remove" => self.accept(false),
            "focus" => match panes::focus(&row.session) {
                Ok(text) => self.notify(text, false),
                Err(text) => self.notify(text, true),
            },
            "rename" => {
                self.renaming = true;
                return Outcome::StartRename;
            }
            _ => {}
        }
        Outcome::None
    }

    /// Finishes entering a name: a non-empty one is saved to the selected row.
    pub fn rename(&mut self, title: &str) {
        self.renaming = false;
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        let Some((board, lock, mut row)) = self.fresh() else {
            return;
        };
        match board::rename(&mut row, title) {
            Ok(()) => {
                if panes::enabled(&board.settings)
                    && !row.session.ended
                    && !agents::exited(&row.session)
                {
                    panes::apply(&row.session, true);
                }
                self.notify(tr!("named: {title}", "названо: {title}", "названо: {title}"), false);
            }
            Err(err) => self.notify(tr!("not saved: {err}", "не записано: {err}", "не записано: {err}"), true),
        }
        drop(lock);
        self.reload();
    }

    fn accept(&mut self, force: bool) {
        let Some((board, lock, mut row)) = self.fresh() else {
            return;
        };
        match board::accept(&mut row, board.now, force) {
            Ok(Accepted::Yes) => {
                let summary = row.summary();
                self.notify(tr!("removed: {summary}", "убрано: {summary}", "прибрано: {summary}"), false);
            }
            // While we were looking at the screen, the session started working again: ask.
            Ok(Accepted::StillActive) => self.confirm = true,
            Err(err) => self.notify(tr!("not saved: {err}", "не записано: {err}", "не записано: {err}"), true),
        }
        drop(lock);
        self.reload();
    }

    /// Answers the agent of the selected session with the default option.
    fn approve(&mut self) {
        // The question the row showed: Enter must answer that one, not another that a
        // sweep elsewhere found meanwhile. `panes::approve` reads the record again under
        // the lock.
        let Some(row) = self.selected_row() else {
            return;
        };
        let (path, shown) = (row.path.clone(), row.session.shown_question());
        match panes::approve(&path, &shown) {
            Ok(text) => self.notify(text, false),
            Err(text) => self.notify(text, true),
        }
        self.reload();
    }

    fn unaccept(&mut self) {
        let Some((_board, lock, mut row)) = self.fresh() else {
            return;
        };
        match board::unaccept(&mut row) {
            Ok(()) => {
                let summary = row.summary();
                self.notify(
                    tr!(
                        "back in the list: {summary}",
                        "возвращено в список: {summary}",
                        "повернуто до списку: {summary}"
                    ),
                    false,
                );
            }
            Err(err) => self.notify(tr!("not saved: {err}", "не записано: {err}", "не записано: {err}"), true),
        }
        drop(lock);
        self.reload();
    }

    /// The selected row, read again from disk under the store lock.
    fn fresh(&mut self) -> Option<(Board, store::Held, Row)> {
        let path = self.selected_row()?.path.clone();
        let board = Board::load();
        match board.fresh(&path) {
            Ok(Some((lock, row))) => Some((board, lock, row)),
            Err(err) => {
                self.notify(tr!("not saved: {err}", "не записано: {err}", "не записано: {err}"), true);
                None
            }
            Ok(None) => {
                self.notify(
                    t!(
                        "this session is no longer in the list",
                        "этой сессии уже нет в списке",
                        "цієї сесії вже немає в списку"
                    ),
                    true,
                );
                None
            }
        }
    }

    /// Sorts the rows again by the current field. The selection stays on the same session.
    fn resort(&mut self) {
        let rows = std::mem::take(&mut self.rows);
        self.set_rows(rows, self.now);
        let sort = self.sort.label();
        self.notify(tr!("sort: {sort}", "сортировка: {sort}", "сортування: {sort}"), false);
    }

    /// Changes the length of the timeline window by `steps` steps: below zero is closer,
    /// above zero is farther.
    fn zoom(&mut self, steps: isize) {
        let at = SPANS
            .iter()
            .position(|span| *span == self.span)
            .unwrap_or(2);
        self.span = SPANS[at.saturating_add_signed(steps).min(SPANS.len() - 1)];
    }

    /// Data for a window `width` logical pixels wide.
    pub fn view(&self, width: f32) -> ViewData {
        let window = Window::ending_at(self.now, self.span, LANE_SLOTS);
        // Rows go one under another; a row with agents is taller.
        let mut top = 0.0;
        let rows: Vec<SessionRow> = self
            .rows
            .iter()
            .map(|row| {
                let mut item = self.session_row(row, window);
                item.top = top;
                top += item.height;
                item
            })
            .collect();
        let counts = Counts::of(self.rows.iter().filter(|row| !row.session.accepted));
        let selected = self.selected_row();
        let details: Vec<DetailField> = match selected {
            Some(row) if self.details => board::details(row, self.now)
                .into_iter()
                .map(|detail| DetailField {
                    key: detail.key.into(),
                    value: detail.value.into(),
                    tone: match detail.tone {
                        Tone::Plain => 0,
                        Tone::Status => 1,
                        Tone::Muted => 2,
                    },
                })
                .collect(),
            _ => Vec::new(),
        };
        let question = match selected {
            Some(row) if self.confirm => {
                let sid = &row.sid;
                let state = if row.view == View::Wait {
                    t!("waiting for you", "ждёт тебя", "чекає на тебе")
                } else {
                    t!("working", "работает", "працює")
                };
                tr!(
                    "{sid} is still {state}. Remove it from the list anyway?  y — yes, any other key — no",
                    "{sid} ещё {state}. Убрать из списка всё равно?  y — да, любая другая клавиша — нет",
                    "{sid} ще {state}. Прибрати зі списку все одно?  y — так, будь-яка інша клавіша — ні"
                )
            }
            _ => String::new(),
        };
        let count = |value: usize| i32::try_from(value).unwrap_or(i32::MAX);
        ViewData {
            lane_width: lane_width(width),
            rows: model(rows),
            ticks: model(ticks(window, width)),
            details: model(details),
            hints: model(hints(width)),
            counts: [
                count(counts.attention),
                count(counts.done),
                count(counts.working),
                count(counts.quiet),
            ],
            clock: Local::now().format("%H:%M").to_string().into(),
            sort: self.sort.label().into(),
            span: span_label(self.span).into(),
            show_all: self.show_all,
            details_open: self.details,
            selected: count(self.selected),
            selected_kind: selected.map_or(kind(View::Idle), |row| kind(row.view)),
            selected_title: selected
                .map(|row| {
                    format!(
                        "{} · {} · {}",
                        row.sid,
                        row.session.label(),
                        board::or_question(&row.session.agent)
                    )
                })
                .unwrap_or_default()
                .into(),
            notice: self
                .notice
                .as_ref()
                .map(|notice| notice.text.clone())
                .unwrap_or_default()
                .into(),
            notice_error: self.notice.as_ref().is_some_and(|notice| notice.error),
            question: question.into(),
            renaming: self.renaming,
        }
    }

    /// A list row for the window.
    fn session_row(&self, row: &Row, window: Window) -> SessionRow {
        let s = &row.session;
        let subtasks = row.subtasks();
        let agents: Vec<SharedString> = row
            .agent_lines(self.now)
            .into_iter()
            .map(SharedString::from)
            .collect();
        // The important parts are drawn last and cover the rest.
        let mut lane = self.history.lane(row, self.now);
        lane.sort_by_key(|segment| segment.phase);
        let span = window.span as f32;
        let segments: Vec<Segment> = lane
            .iter()
            .filter(|segment| segment.to > window.start && segment.from < window.end())
            .map(|segment| {
                let start = ((segment.from - window.start) as f32 / span).clamp(0.0, 1.0);
                let end = ((segment.to - window.start) as f32 / span).clamp(0.0, 1.0);
                Segment {
                    start,
                    width: end - start,
                    phase: segment.phase as i32,
                }
            })
            .collect();
        SessionRow {
            sid: row.sid.as_str().into(),
            kind: kind(row.view),
            status: row.view.label().into(),
            agent: board::or_question(&s.agent).into(),
            task: s.label().into(),
            place: short_place(row.place()).into(),
            age: coarse_age(self.now - s.updated).into(),
            headline: row.headline().into(),
            subtasks: if subtasks == "—" {
                SharedString::new()
            } else {
                subtasks.into()
            },
            accepted: s.accepted,
            segments: model(segments),
            height: ROW_HEIGHT + AGENT_LINE * agents.len() as f32,
            agents: model(agents),
            top: 0.0,
        }
    }
}

/// Age of a row to the minute: while idle, the window is updated once a minute.
fn coarse_age(seconds: i64) -> String {
    if seconds < 60 {
        tr!("<1m", "<1м", "<1хв")
    } else {
        age(seconds)
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// Kind of a row as a number, as the window description reads it: the colour is chosen by it.
fn kind(view: View) -> i32 {
    match view {
        View::Wait => 0,
        View::Err => 1,
        View::Lost => 2,
        View::Stuck => 3,
        View::Work => 4,
        View::Quiet => 5,
        View::Idle => 6,
        View::Done => 7,
        View::Background => 8,
    }
}

/// Width of the timeline: a third of the window, and a narrow window has no timelines.
fn lane_width(width: f32) -> f32 {
    if width < LANE_FROM_WIDTH {
        0.0
    } else {
        (width * 0.34).max(180.0)
    }
}

/// Labels of the scale above the timelines: round local times that overlap neither each
/// other nor the label of the window length at the left edge.
fn ticks(window: Window, width: f32) -> Vec<Tick> {
    // A label like `17:00` with its gap takes about 56 pixels.
    let labels = (lane_width(width) / 56.0).floor().max(1.0) as usize;
    let offset = i64::from(Local::now().offset().local_minus_utc());
    window
        .marks(window.label_step(labels * 7), offset)
        .into_iter()
        .filter_map(|mark| {
            let position = (mark - window.start) as f32 / window.span as f32;
            let local = (mark + offset).rem_euclid(86_400);
            (0.1..0.9).contains(&position).then(|| Tick {
                position,
                label: format!("{:02}:{:02}", local / 3_600, local % 3_600 / 60).into(),
            })
        })
        .collect()
}

/// Key hints: as many as fit in a window `width` wide.
fn hints(width: f32) -> Vec<Hint> {
    let hint = |key: &str, text: &str| Hint {
        key: key.into(),
        text: text.into(),
    };
    let lanes = width >= LANE_FROM_WIDTH;
    let mut out = vec![
        hint("↑↓", t!("select", "выбор", "вибір")),
        hint("Enter", t!("details", "подробности", "подробиці")),
    ];
    out.extend([
        hint("a", t!("approve", "принять", "прийняти")),
        hint("x", t!("remove", "убрать", "прибрати")),
        hint("g", t!("go to", "перейти", "перейти")),
    ]);
    if width >= 760.0 {
        out.extend([
            hint("n", t!("name", "назвать", "назвати")),
            hint("s", t!("sort", "сортировка", "сортування")),
        ]);
    }
    if lanes && width >= 900.0 {
        out.push(hint("+/-", t!("timeline zoom", "масштаб ленты", "масштаб стрічки")));
    }
    if width >= 1040.0 {
        out.push(hint("Tab", t!("all", "все", "усі")));
    }
    out.push(hint("q", t!("quit", "выход", "вихід")));
    if width < 520.0 {
        out.drain(..2);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use disp::model::{Session, Status};
    use slint::Model;

    use super::*;

    fn row(agent: &str, task: &str, status: Status, updated: i64) -> Row {
        // The test expectations are written in Russian.
        disp::i18n::set(disp::i18n::Lang::Ru);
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

    fn state() -> State {
        disp::i18n::set(disp::i18n::Lang::Ru);
        let paths = Paths {
            state_dir: PathBuf::from("/nonexistent/state"),
            sessions: PathBuf::from("/nonexistent/state/sessions"),
            conf_file: PathBuf::from("/nonexistent/env"),
        };
        let mut state = State::empty(paths);
        state.set_rows(
            vec![
                row("codex", "done", Status::Done, 800),
                row("claude", "wait", Status::Waiting, 900),
                row("claude", "work", Status::Working, 990),
            ],
            1000,
        );
        state
    }

    fn tasks(state: &State) -> Vec<&str> {
        state
            .rows
            .iter()
            .map(|row| row.session.task.as_str())
            .collect()
    }

    #[test]
    fn rows_are_sorted_and_selection_moves() {
        let mut state = state();
        assert_eq!(tasks(&state), ["wait", "work", "done"]);
        assert_eq!(state.key(Pressed::Down), Outcome::Reveal);
        assert_eq!(state.key(Pressed::Char('о')), Outcome::Reveal);
        assert_eq!(state.selected, 2);
        state.key(Pressed::Home);
        assert_eq!(state.selected, 0);
        // Sorting by task; the selection stays on the same session.
        state.key(Pressed::Char('s'));
        state.key(Pressed::Char('s'));
        assert_eq!(tasks(&state), ["done", "wait", "work"]);
        assert_eq!(state.selected, 1);
        assert_eq!(state.key(Pressed::Char('q')), Outcome::Quit);
    }

    #[test]
    fn active_session_is_asked_about_before_removing() {
        let mut state = state();
        assert_eq!(state.key(Pressed::Char('x')), Outcome::None);
        assert!(state.confirm);
        let view = state.view(960.0);
        assert_eq!(
            view.question.as_str(),
            "0000wait ещё ждёт тебя. Убрать из списка всё равно?  y — да, любая другая клавиша — нет"
                .replace("0000wait", &state.rows[0].sid)
        );
        // Any other key is a no.
        state.key(Pressed::Char('n'));
        assert!(!state.confirm);
        assert_eq!(
            state.notice.as_ref().map(|notice| notice.text.as_str()),
            Some("не убрано")
        );
        assert_eq!(state.key(Pressed::Char('n')), Outcome::StartRename);
        assert!(state.renaming);
        // An empty name cancels the input; the files are not touched.
        state.rename("   ");
        assert!(!state.renaming);
    }

    #[test]
    fn answer_is_only_for_a_waiting_agent() {
        let mut state = state();
        // The second row is working: there is nothing to answer, the key press is not sent.
        state.key(Pressed::Down);
        assert_eq!(state.key(Pressed::Char('a')), Outcome::None);
        assert_eq!(
            state.notice.as_ref().map(|notice| notice.text.as_str()),
            Some("агент сейчас ничего не спрашивает")
        );
        // Space no longer does anything.
        assert_eq!(state.key(Pressed::Char(' ')), Outcome::None);
        assert!(!state.confirm);
    }

    #[test]
    fn view_describes_rows_for_the_window() {
        let mut state = state();
        state.rows[2].session.accepted = true;
        state.details = true;
        let view = state.view(960.0);
        let rows: Vec<SessionRow> = view.rows.iter().collect();
        assert_eq!(rows.len(), 3);
        assert_eq!((rows[0].kind, rows[1].kind, rows[2].kind), (0, 4, 7));
        assert_eq!(rows[0].status.as_str(), "! ЖДЁТ");
        assert_eq!(rows[0].place.as_str(), "dev#3");
        assert_eq!(rows[0].age.as_str(), "1м");
        assert_eq!(rows[1].age.as_str(), "<1м");
        assert_eq!(rows[2].headline.as_str(), "[убрано] Задача done");
        assert!(rows[2].accepted);
        // An accepted row is not counted.
        assert_eq!(view.counts, [1, 0, 1, 0]);
        assert_eq!(view.selected_kind, 0);
        let details: Vec<DetailField> = view.details.iter().collect();
        assert_eq!(details[0].key.as_str(), "статус");
        assert_eq!(details[0].tone, 1);
        assert_eq!(view.sort.as_str(), "статус ▲");
        assert_eq!(view.span.as_str(), "3ч");
    }

    #[test]
    fn lane_segments_are_fractions_of_the_window() {
        let mut state = state();
        state.history = History::from_events(&[disp::store::JournalEvent {
            ts: 100,
            agent: "claude".to_string(),
            sid: "0000-work".to_string(),
            to: "working".to_string(),
            ..disp::store::JournalEvent::default()
        }]);
        state.span = 1_800;
        let window = Window {
            start: -800,
            span: 1_800,
        };
        let work = state
            .rows
            .iter()
            .find(|row| row.session.task == "work")
            .map(|row| state.session_row(row, window));
        let segments: Vec<Segment> = work
            .map(|row| row.segments.iter().collect())
            .unwrap_or_default();
        assert_eq!(segments.len(), 1);
        // A segment from 100 to 1000 in a window from −800 of length 1800: from the middle
        // to the right edge.
        assert!((segments[0].start - 0.5).abs() < 1e-6);
        assert!((segments[0].width - 0.5).abs() < 1e-6);
        assert_eq!(segments[0].phase, 3);
    }

    #[test]
    fn idle_window_is_refreshed_once_a_minute() {
        let mut state = state();
        // Without details the time in the fingerprint is in minutes, with details in seconds.
        assert_eq!(state.stamp(119).1, 1);
        assert_eq!(state.stamp(120).1, 2);
        state.details = true;
        assert_eq!(state.stamp(119).1, 119);
        assert_eq!(coarse_age(59), "<1м");
        assert_eq!(coarse_age(61), "1м");
    }

    #[test]
    fn notice_lives_from_now_even_when_rows_are_old() {
        let mut state = state();
        // The rows were reread long ago: their time is a minute behind.
        state.now = config::now() - 60;
        state.notify("эта сессия не в zellij: vscode", true);
        let until = state.notice.as_ref().map_or(0, |notice| notice.until);
        assert!(until >= config::now() + NOTICE_SEC - 1);
        // Rows reread with the same lag do not clear the message.
        let rows = std::mem::take(&mut state.rows);
        state.set_rows(rows, config::now() - 60);
        assert!(state.notice.is_some());
    }

    #[test]
    fn narrow_window_gets_fewer_hints() {
        let keys = |width: f32| -> Vec<String> {
            hints(width)
                .iter()
                .map(|hint| hint.key.to_string())
                .collect()
        };
        assert_eq!(keys(480.0), ["a", "x", "g", "q"]);
        assert_eq!(keys(640.0), ["↑↓", "Enter", "a", "x", "g", "q"]);
        assert!(keys(1100.0).contains(&"Tab".to_string()));
    }
}
