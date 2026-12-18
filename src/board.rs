//! The board: sessions prepared for display, and what a person does with them.
//!
//! Both the commands (`disp ls`, `disp ok`) and the live panel (`disp watch`) use it,
//! so the rules of filtering, sorting and acceptance are written once.

use std::cmp::Ordering;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::{self, Paths, Settings};
use crate::detect;
use crate::error::Result;
use crate::model::{Session, Status, SubAgent, View};
use crate::panes;
use crate::procs::{self, Activity};
use crate::store::{self, Held, JournalEvent, Store};
use crate::text::{age, dur, home_relative, local_time, unmarked};
use crate::{t, tr};

/// How many seconds an idle session stays in the table.
const IDLE_VISIBLE_SEC: i64 = 43_200;

/// Settles the quiet rows and the rows that wait for background work by the processes of
/// their agents. `/proc` is looked at only if there are such rows.
fn settle_quiet(rows: &mut [Row], now: i64) {
    let quiet: Vec<usize> = (0..rows.len())
        .filter(|index| matches!(rows[*index].view, View::Quiet | View::Background))
        .collect();
    if quiet.is_empty() {
        return;
    }
    let sessions: Vec<&Session> = quiet.iter().map(|index| &rows[*index].session).collect();
    let activities = procs::activities(&sessions, now);
    for (index, activity) in quiet.into_iter().zip(activities) {
        rows[index].settle(&activity, now);
    }
}

/// A session together with what is computed for display.
#[derive(Clone, Debug)]
pub struct Row {
    /// The session file.
    pub path: PathBuf,
    /// The session record.
    pub session: Session,
    /// The short id.
    pub sid: String,
    /// The view on the board.
    pub view: View,
    /// What the process check of a quiet session showed: a running command or a closed agent.
    pub note: Option<String>,
}

impl Row {
    /// Prepares a session for display at the moment `now`.
    pub fn new(path: PathBuf, session: Session, now: i64, stale_min: i64) -> Self {
        let sid = session.short_id();
        let view = session.view(now, stale_min);
        Row {
            path,
            session,
            sid,
            view,
            note: None,
        }
    }

    /// Settles the view of the session by its processes (`procs::Activity`).
    ///
    /// Quiet: a command is running, so the session works; no agent, so it is lost; the agent
    /// is alive with no commands, so it is stuck. Waiting for background work: a command is
    /// running, so that is the work, and it shows which; no agent, so it is lost. Alive with
    /// no commands means it waits not for a command but for agents or a monitor.
    pub fn settle(&mut self, activity: &Activity, now: i64) {
        if self.view == View::Background {
            match activity {
                Activity::Command { text, since } => {
                    let took = age(now - since);
                    self.note = Some(tr!(
                        "command {took}: {text}",
                        "команда {took}: {text}",
                        "команда {took}: {text}"
                    ));
                }
                Activity::Gone => {
                    self.view = View::Lost;
                    self.note = Some(tr!("agent closed", "агент закрыт", "агент закрито"));
                }
                Activity::Stuck | Activity::Unknown => {}
            }
            return;
        }
        if self.view != View::Quiet {
            return;
        }
        match activity {
            Activity::Command { text, since } => {
                self.view = View::Work;
                let took = age(now - since);
                self.note = Some(tr!("command {took}: {text}", "команда {took}: {text}", "команда {took}: {text}"));
            }
            Activity::Gone => {
                self.view = View::Lost;
                self.note = Some(tr!("agent closed", "агент закрыт", "агент закрито"));
            }
            Activity::Stuck => self.view = View::Stuck,
            Activity::Unknown => {}
        }
    }

    /// The key of the row, which does not change on re-sorting: the agent and the full
    /// session id.
    pub fn key(&self) -> String {
        format!("{}-{}", self.session.agent, self.session.session_id)
    }

    /// The WHERE column: the place of the session, or a mark for a closed one.
    pub fn place(&self) -> &str {
        if self.session.ended {
            t!("closed", "закрыта", "закрита")
        } else {
            or_question(&self.session.place)
        }
    }

    /// The WHAT column: the status detail and the title.
    pub fn what(&self) -> String {
        let s = &self.session;
        let detail = [self.note.as_deref().unwrap_or_default(), s.detail.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        if detail.is_empty() {
            s.title.clone()
        } else {
            format!("{detail} · {}", s.title)
        }
    }

    /// The SUB column: `1/3` subtasks, `a2` running agents, `b1` background tasks.
    pub fn subtasks(&self) -> String {
        let s = &self.session;
        let mut out = if s.subtasks.is_empty() {
            "—".to_string()
        } else {
            let done = s.subtasks.values().filter(|task| task.d).count();
            format!("{done}/{}", s.subtasks.len())
        };
        // Agents show in their files, and the started and finished ones in hook events too.
        let running = s.agents.iter().filter(|agent| agent.running).count();
        let count = running.max(usize::try_from(s.subagents).unwrap_or(0));
        if count > 0 {
            out.push_str(&tr!(" a{count}", " а{count}", " а{count}"));
        }
        // Background agents are already counted above: the background tasks are then the same.
        let background_agents = s.agents.iter().any(|agent| agent.background);
        if s.bg > 0 && !background_agents {
            let count = s.bg;
            out.push_str(&tr!(" b{count}", " ф{count}", " ф{count}"));
        }
        out
    }

    /// Lines of the running agents of the session to show under its row: at most
    /// `AGENT_LINES`; if there are more agents, the last line says how many more.
    pub fn agent_lines(&self, now: i64) -> Vec<String> {
        let running: Vec<&SubAgent> = self
            .session
            .agents
            .iter()
            .filter(|agent| agent.running)
            .collect();
        if running.len() <= AGENT_LINES {
            return running.iter().map(|agent| agent_text(agent, now)).collect();
        }
        let mut lines: Vec<String> = running[..AGENT_LINES - 1]
            .iter()
            .map(|agent| agent_text(agent, now))
            .collect();
        let more = running.len() + 1 - AGENT_LINES;
        lines.push(tr!(
            "… {more} more agents",
            "… ещё агентов: {more}",
            "… ще агентів: {more}"
        ));
        lines
    }

    /// The WHAT column for the panel, with a mark of acceptance. A session without a title
    /// shows its last prompt, or, if there is none either, the start of its last reply.
    pub fn headline(&self) -> String {
        let s = &self.session;
        let filled = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
        let mut what = self.what();
        if s.title.is_empty() {
            let fallback = filled(&s.last_prompt).or_else(|| {
                filled(&s.last_reply).map(|reply| {
                    let reply = unmarked(&reply);
                    tr!("reply: {reply}", "ответ: {reply}", "відповідь: {reply}")
                })
            });
            what.push_str(&fallback.unwrap_or_default());
        }
        if s.accepted {
            tr!("[removed] {what}", "[убрано] {what}", "[прибрано] {what}")
        } else {
            what
        }
    }

    /// A line for acceptance messages: the task, the agent and the title.
    pub fn summary(&self) -> String {
        let s = &self.session;
        format!(
            "{} [{}] {}",
            or_question(&s.task),
            or_question(&s.agent),
            s.title
        )
    }

    /// Whether work is going on in the session: such a session cannot be removed from the
    /// list without explicit confirmation. A session whose agent is gone (the process check)
    /// is not working.
    pub fn is_active(&self) -> bool {
        let s = &self.session;
        matches!(s.status, Status::Working | Status::Waiting) && !s.ended && self.view != View::Lost
    }
}

/// The place without the word `zellij:`: in a narrow column the session and the pane number
/// matter.
pub fn short_place(place: &str) -> &str {
    place.strip_prefix("zellij:").unwrap_or(place)
}

/// How to highlight a field of the session details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Plain text.
    Plain,
    /// In the colour of the session status.
    Status,
    /// Muted: auxiliary or already done.
    Muted,
}

/// A field of the session details: a name and a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detail {
    /// The name of the field; empty for a continuation of the previous one (subtask lines).
    pub key: &'static str,
    /// The value.
    pub value: String,
    /// How to highlight the value.
    pub tone: Tone,
}

/// The session details for display: status, title, prompt, reply, directories, times,
/// subtasks. Empty fields are left out.
pub fn details(row: &Row, now: i64) -> Vec<Detail> {
    let s = &row.session;
    let mut out = Vec::new();
    let mut field = |key: &'static str, value: String, tone: Tone| {
        if !value.is_empty() {
            out.push(Detail { key, value, tone });
        }
    };

    let mut status = row.view.label().to_string();
    if !s.detail.is_empty() {
        status.push_str(&format!(" · {}", s.detail));
    }
    if s.ended {
        status.push_str(t!(" · session closed", " · сессия закрыта", " · сесію закрито"));
        if let Some(reason) = s.end_reason.as_deref().filter(|reason| !reason.is_empty()) {
            status.push_str(&format!(" ({reason})"));
        }
    }
    if s.accepted {
        status.push_str(t!(" · removed from the list", " · убрано из списка", " · прибрано зі списку"));
    }
    field(t!("status", "статус", "статус"), status, Tone::Status);
    field(t!("what", "что", "що"), s.title.clone(), Tone::Plain);
    if let Some(prompt) = s.last_prompt.as_deref().filter(|text| *text != s.title) {
        field(t!("prompt", "промпт", "промпт"), prompt.to_string(), Tone::Plain);
    }
    if let Some(reply) = s.last_reply.as_deref() {
        field(t!("reply", "ответ", "відповідь"), reply.to_string(), Tone::Plain);
    }
    field(t!("where", "где", "де"), or_question(&s.place).to_string(), Tone::Plain);
    // "directory" is the one the task is named after: the project the agent works on, or
    // the launch directory if there is no separate project. The others show when they differ.
    let root = s.root.as_deref().unwrap_or(&s.cwd);
    let home = s.project.as_deref().unwrap_or(root);
    field(t!("directory", "каталог", "каталог"), home_relative(home), Tone::Plain);
    if home != root {
        field(t!("started in", "запущен в", "запущено в"), home_relative(root), Tone::Plain);
    }
    if s.cwd != home && s.cwd != root {
        field(t!("now in", "сейчас в", "зараз у"), home_relative(&s.cwd), Tone::Plain);
    }

    let started = local_time(s.started, "%d.%m %H:%M");
    let ago = age(now - s.updated);
    let mut times = vec![
        tr!("started {started}", "начата {started}", "почато {started}"),
        tr!("last event {ago} ago", "событие {ago} назад", "подія {ago} тому"),
    ];
    match (s.turn_started, s.done_at) {
        (Some(from), _) if s.status == Status::Working => {
            let took = dur(now - from);
            times.push(tr!("turn running {took}", "ход идёт {took}", "хід триває {took}"));
        }
        (Some(from), Some(to)) if to >= from => {
            let took = dur(to - from);
            times.push(tr!("turn took {took}", "ход занял {took}", "хід тривав {took}"));
        }
        _ => {}
    }
    field(t!("time", "время", "час"), times.join(" · "), Tone::Plain);

    let mut extra = Vec::new();
    if s.subagents > 0 && s.agents.is_empty() {
        let count = s.subagents;
        extra.push(tr!("subagents running: {count}", "субагентов в работе: {count}", "субагентів у роботі: {count}"));
    }
    if s.bg > 0 {
        let count = s.bg;
        extra.push(tr!("background tasks: {count}", "фоновых задач: {count}", "фонових задач: {count}"));
    }
    field(t!("also", "ещё", "ще"), extra.join(" · "), Tone::Plain);
    field(t!("session", "сессия", "сесія"), s.session_id.clone(), Tone::Muted);
    if !s.agents.is_empty() {
        let running = s.agents.iter().filter(|agent| agent.running).count();
        let total = s.agents.len();
        field(
            t!("agents", "агенты", "агенти"),
            tr!(
                "running {running} of {total}",
                "работают {running} из {total}",
                "працюють {running} з {total}"
            ),
            Tone::Plain,
        );
        for agent in &s.agents {
            let tone = if agent.running {
                Tone::Plain
            } else {
                Tone::Muted
            };
            field("", agent_text(agent, now), tone);
        }
    }
    if !s.subtasks.is_empty() {
        field(t!("subtasks", "подзадачи", "підзадачі"), row.subtasks(), Tone::Plain);
        for task in s.subtasks.values() {
            let (mark, tone) = if task.d {
                ("[x]", Tone::Muted)
            } else {
                ("[ ]", Tone::Plain)
            };
            field("", format!("{mark} {}", task.s), tone);
        }
    }
    out
}

/// How many running agents to show as lines under the session.
pub const AGENT_LINES: usize = 4;

/// An agent in one line: `● general-purpose: Survey wiki · 7m`. For a running agent, how
/// long it has been working; for a finished one, how long it worked.
pub fn agent_text(agent: &SubAgent, now: i64) -> String {
    let mark = if agent.running { "●" } else { "✓" };
    let kind = if agent.kind.is_empty() {
        t!("agent", "агент", "агент")
    } else {
        agent.kind.as_str()
    };
    let end = if agent.running { now } else { agent.updated };
    let took = age(end - agent.started);
    if agent.what.is_empty() {
        format!("{mark} {kind} · {took}")
    } else {
        format!("{mark} {kind}: {} · {took}", agent.what)
    }
}

/// The text, or a question mark if there is no text.
pub fn or_question(text: &str) -> &str {
    if text.is_empty() { "?" } else { text }
}

/// The field the session list is sorted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortKey {
    /// By status: those that need a person, working, idle, done.
    #[default]
    Status,
    /// By agent name.
    Agent,
    /// By task name.
    Task,
    /// By place: the zellij session and the pane number.
    Place,
    /// By age: those with a recent event first.
    Age,
}

impl SortKey {
    /// The next field in a cycle, in the order of the table columns.
    pub fn next(self) -> SortKey {
        match self {
            SortKey::Status => SortKey::Agent,
            SortKey::Agent => SortKey::Task,
            SortKey::Task => SortKey::Place,
            SortKey::Place => SortKey::Age,
            SortKey::Age => SortKey::Status,
        }
    }

    /// The name of the field for messages.
    pub fn title(self) -> &'static str {
        match self {
            SortKey::Status => t!("status", "статус", "статус"),
            SortKey::Agent => t!("agent", "агент", "агент"),
            SortKey::Task => t!("task", "задача", "завдання"),
            SortKey::Place => t!("where", "где", "де"),
            SortKey::Age => t!("age", "возраст", "вік"),
        }
    }
}

/// The order of the list rows: a field and a direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sort {
    /// The sort field.
    pub key: SortKey,
    /// Reverse order.
    pub reversed: bool,
}

impl Sort {
    /// The field and the direction in words: `task ▲`, `age ▼`.
    pub fn label(self) -> String {
        format!("{} {}", self.key.title(), self.arrow())
    }

    /// The arrow of the direction: `▲` for normal order, `▼` for reverse.
    pub fn arrow(self) -> char {
        if self.reversed { '▼' } else { '▲' }
    }
}

/// Sorts the rows. Rows equal by the chosen field go by status, and within a status the
/// oldest is higher.
pub fn sort_rows(rows: &mut [Row], sort: Sort) {
    rows.sort_by(|a, b| {
        let primary = match sort.key {
            SortKey::Status => Ordering::Equal,
            SortKey::Agent => lowercase(&a.session.agent).cmp(&lowercase(&b.session.agent)),
            SortKey::Task => lowercase(&a.session.label()).cmp(&lowercase(&b.session.label())),
            SortKey::Place => place_key(a).cmp(&place_key(b)),
            SortKey::Age => b.session.updated.cmp(&a.session.updated),
        };
        primary.then_with(|| (a.view, a.session.updated).cmp(&(b.view, b.session.updated)))
    });
    if sort.reversed {
        rows.reverse();
    }
}

fn lowercase(text: &str) -> String {
    text.to_lowercase()
}

/// The sort key by place: zellij panes by session and number (the number as a number, so
/// that `#10` comes after `#9`), then other places alphabetically, closed sessions last.
fn place_key(row: &Row) -> (u8, String, u64, String) {
    if row.session.ended {
        return (2, String::new(), 0, String::new());
    }
    match panes::target(&row.session.place) {
        Some((zellij, pane)) => (
            0,
            lowercase(zellij),
            pane.parse().unwrap_or(u64::MAX),
            String::new(),
        ),
        None => (1, String::new(), 0, lowercase(&row.session.place)),
    }
}

/// A summary of the board rows for the top line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Need a person: waiting, failed, lost, stuck.
    pub attention: usize,
    /// Done, but not yet removed from the list.
    pub done: usize,
    /// Working.
    pub working: usize,
    /// Listed as working and silent for a long time, with no way to check what is with them.
    pub quiet: usize,
}

impl Counts {
    /// Counts the summary of the rows.
    pub fn of<'a>(rows: impl IntoIterator<Item = &'a Row>) -> Self {
        let views: Vec<View> = rows.into_iter().map(|row| row.view).collect();
        let count = |wanted: &[View]| views.iter().filter(|view| wanted.contains(view)).count();
        Counts {
            attention: count(&[View::Wait, View::Err, View::Lost, View::Stuck]),
            done: count(&[View::Done]),
            working: count(&[View::Work, View::Background]),
            quiet: count(&[View::Quiet]),
        }
    }

    /// The summary in one line, in the order of the table: waiting for you, working, quiet,
    /// done.
    pub fn line(&self) -> String {
        self.line_with_idle(0)
    }

    /// The summary in one line, with the idle ones if there are any: between quiet and done,
    /// where they also stand in the table.
    pub fn line_with_idle(&self, idle: usize) -> String {
        let idle = if idle > 0 {
            tr!(" · idle: {idle}", " · простой: {idle}", " · простій: {idle}")
        } else {
            String::new()
        };
        let Counts {
            attention,
            working,
            quiet,
            done,
        } = *self;
        tr!(
            "waiting: {attention} · working: {working} · quiet: {quiet}{idle} · done: {done}",
            "ждут тебя: {attention} · работают: {working} · молчат: {quiet}{idle} · готово: {done}",
            "чекають на тебе: {attention} · працюють: {working} · мовчать: {quiet}{idle} · готово: {done}"
        )
    }
}

/// The open store, the settings and the current time: what every command starts with.
#[derive(Clone, Debug)]
pub struct Board {
    /// The state files.
    pub store: Store,
    /// The settings.
    pub settings: Settings,
    /// The current time in unix seconds.
    pub now: i64,
}

impl Board {
    /// Opens the store from the environment variables and reads the settings.
    pub fn load() -> Self {
        let store = Store::new(Paths::from_env());
        let settings = Settings::load(&store.paths.conf_file);
        Board {
            store,
            settings,
            now: config::now(),
        }
    }

    /// After how many minutes of silence a working session counts as quiet.
    pub fn stale_min(&self) -> i64 {
        self.settings.int("DISP_STALE_MIN", 30)
    }

    /// Prepares one session for display.
    pub fn row(&self, path: PathBuf, session: Session) -> Row {
        Row::new(path, session, self.now, self.stale_min())
    }

    /// The session from the file `path`, read again under the store lock: between the display
    /// and the person's action the hook may have changed the file. The lock is held while the
    /// first element of the result lives. `Ok(None)` if the file is gone; an error when the
    /// session must not be changed now ([`Store::lock`]).
    pub fn fresh(&self, path: &Path) -> Result<Option<(Held, Row)>> {
        let lock = self.store.lock()?;
        let Some(session) = store::read_session(path) else {
            return Ok(None);
        };
        let mut row = self.row(path.to_path_buf(), session);
        settle_quiet(std::slice::from_mut(&mut row), self.now);
        Ok(Some((lock, row)))
    }

    /// All sessions in the order of file names; quiet ones settled by their processes.
    pub fn rows(&self) -> Vec<Row> {
        self.records().0
    }

    /// The same, and what is there and cannot be read ([`Store::records`]).
    pub fn records(&self) -> (Vec<Row>, Vec<PathBuf>) {
        let (sessions, unread) = self.store.records();
        let mut rows: Vec<Row> = sessions
            .into_iter()
            .map(|(path, session)| self.row(path, session))
            .collect();
        settle_quiet(&mut rows, self.now);
        (rows, unread)
    }

    /// The board rows sorted by status: on top what needs a person, then the working ones,
    /// done ones last; within a group, the oldest first.
    /// Without `all`, removed sessions and those idle for a long time are hidden.
    pub fn visible(&self, all: bool) -> Vec<Row> {
        let mut rows = self.rows();
        if !all {
            rows.retain(|row| {
                let s = &row.session;
                let stale_idle =
                    row.view == View::Idle && (s.ended || self.now - s.updated > IDLE_VISIBLE_SEC);
                !s.accepted && !stale_idle
            });
        }
        sort_rows(&mut rows, Sort::default());
        rows
    }
}

/// How an attempt to accept the result ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accepted {
    /// The session is removed from the list and the record is saved.
    Yes,
    /// The session is still working or waiting for a person; without `force` it is not
    /// accepted.
    StillActive,
}

/// Accepts the result of a session. An active session cannot be accepted: it would vanish
/// from the list while it is still working or waiting for a person; `force` lifts this
/// restriction.
///
/// The caller holds the store lock and passes a row it has just read.
pub fn accept(row: &mut Row, now: i64, force: bool) -> Result<Accepted> {
    if !force && row.is_active() {
        return Ok(Accepted::StillActive);
    }
    row.session.accepted = true;
    row.session.accepted_at = Some(now);
    store::write_session(&row.path, &row.session)?;
    Ok(Accepted::Yes)
}

/// Returns an accepted session to the list.
///
/// The caller holds the store lock and passes a row it has just read.
pub fn unaccept(row: &mut Row) -> Result<()> {
    row.session.accepted = false;
    row.session.accepted_at = None;
    store::write_session(&row.path, &row.session)
}

/// Gives the row a title that events of the agent will no longer overwrite.
///
/// The caller holds the store lock and passes a row it has just read.
pub fn rename(row: &mut Row, title: &str) -> Result<()> {
    row.session.title = title.to_string();
    row.session.tsrc = Some("name".to_string());
    store::write_session(&row.path, &row.session)
}

/// What to add to a session record written by an earlier version.
struct Repair {
    /// The session file.
    path: PathBuf,
    /// The launch directory, if the record has none.
    root: Option<String>,
    /// The project the agent works on, if it has not been determined.
    project: Option<String>,
    /// The directory to name the task by again.
    rename_by: Option<String>,
}

/// Adds the launch directory of the agent and the project it works on to records of earlier
/// versions, and corrects the task by them. Returns how many records changed.
///
/// The hook does the same on session events, but a session in which nothing happens would
/// keep showing the task by a temporary directory.
pub fn repair_roots(board: &Board) -> usize {
    // The directories are looked up without the lock: for Claude Code this reads its
    // transcript.
    let repairs: Vec<Repair> = board
        .rows()
        .into_iter()
        .filter_map(|row| {
            let s = &row.session;
            let launched = (s.root.is_none() && s.agent == "claude")
                .then(|| detect::claude_launch_dir(&s.session_id))
                .flatten();
            // The task changes only when the launch directory is known exactly: for other
            // sessions the current directory is kept, and the name, which may have been set
            // by hand, is left alone.
            let exact = launched.is_some();
            let new_root = match &s.root {
                Some(_) => None,
                None => launched.or_else(|| (!s.cwd.is_empty()).then(|| s.cwd.clone())),
            };
            let root = s.root.clone().or_else(|| new_root.clone())?;
            // The project is not determined yet, and the last known directory of the agent
            // is deeper than the launch directory: it probably works there.
            let project = (s.project.is_none() && s.cwd != root)
                .then(|| detect::project_dir(&root, Path::new(&s.cwd), true, None))
                .flatten();
            let rename_by = project.clone().or_else(|| exact.then(|| root.clone()));
            (new_root.is_some() || project.is_some()).then_some(Repair {
                path: row.path,
                root: new_root,
                project,
                rename_by,
            })
        })
        .collect();
    if repairs.is_empty() {
        return 0;
    }
    let Ok(_lock) = board.store.lock() else {
        return 0;
    };
    let mut repaired = 0;
    for repair in repairs {
        let Some(mut session) = store::read_session(&repair.path) else {
            continue;
        };
        // While the directories were looked up, the hook may have filled in the record: its
        // data is more exact.
        let mut changed = false;
        if session.root.is_none() && repair.root.is_some() {
            session.root = repair.root;
            changed = true;
        }
        if session.project.is_none() && repair.project.is_some() {
            session.project = repair.project;
            changed = true;
        }
        if !changed {
            continue;
        }
        if let Some(dir) = &repair.rename_by {
            let (task, branch) = detect::project(dir);
            session.task = task;
            session.branch = branch;
        }
        if store::write_session(&repair.path, &session).is_ok() {
            repaired += 1;
        }
    }
    repaired
}

/// The last `limit` entries of the journal of status changes, oldest first. Lines that do not read
/// are passed over.
pub fn journal(paths: &Paths, limit: usize) -> Vec<JournalEvent> {
    let bytes = fs::read(paths.events()).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(limit)..]
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// All entries of the journal, oldest first, or why they cannot be read. A journal that is not there
/// is empty. One with a line that is no entry is not read in part: for whoever goes by it, nobody
/// knows which session that line was about.
pub fn read_journal(paths: &Paths) -> io::Result<Vec<JournalEvent>> {
    let bytes = match fs::read(paths.events()) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        bytes => bytes?,
    };
    let is_whole = |event: &JournalEvent| {
        let told = [&event.agent, &event.sid, &event.from, &event.to];
        event.ts > 0 && told.iter().all(|it| !it.is_empty())
    };
    bytes
        .split(|byte| *byte == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.trim_ascii().is_empty())
        .map(|(at, line)| {
            let event = serde_json::from_slice(line).ok().filter(is_whole);
            event.ok_or_else(|| {
                let what = format!("line {} is not an entry", at + 1);
                io::Error::new(io::ErrorKind::InvalidData, what)
            })
        })
        .collect()
}

/// The name of a journal status as a person sees it.
pub fn status_name(status: &str) -> &str {
    match status {
        "new" => t!("new", "новая", "нова"),
        "idle" => t!("idle", "простой", "простій"),
        "working" => t!("working", "работает", "працює"),
        "waiting" => t!("WAITING", "ЖДЁТ", "ЧЕКАЄ"),
        "done" => t!("DONE", "ГОТОВО", "ГОТОВО"),
        "error" => t!("FAILED", "СБОЙ", "ЗБІЙ"),
        "ended" => t!("closed", "закрыта", "закрита"),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Subtask;

    fn row(status: Status, ended: bool) -> Row {
        let session = Session {
            agent: "claude".to_string(),
            session_id: "aaaaaaaa-1111-4111-8111-00000000a1b2".to_string(),
            task: "site-31".to_string(),
            title: "Починить импорт цен".to_string(),
            status,
            ended,
            updated: 1000,
            ..Session::default()
        };
        Row::new(PathBuf::from("/nonexistent/x.json"), session, 1000, 30)
    }

    #[test]
    fn columns_describe_the_session() {
        let mut waiting = row(Status::Waiting, false);
        waiting.session.detail = "нужно разрешение: Bash".to_string();
        waiting.session.place = "zellij:dev#3".to_string();
        waiting.session.subtasks.insert(
            "1".to_string(),
            Subtask {
                s: "Шаг".to_string(),
                d: true,
            },
        );
        waiting
            .session
            .subtasks
            .insert("2".to_string(), Subtask::default());
        waiting.session.subagents = 2;
        assert_eq!(
            waiting.what(),
            "нужно разрешение: Bash · Починить импорт цен"
        );
        assert_eq!(waiting.place(), "zellij:dev#3");
        assert_eq!(waiting.subtasks(), "1/2 а2");
        assert_eq!(waiting.summary(), "site-31 [claude] Починить импорт цен");
        assert_eq!(waiting.key(), "claude-aaaaaaaa-1111-4111-8111-00000000a1b2");

        let closed = row(Status::Done, true);
        assert_eq!(closed.place(), "закрыта");
        assert_eq!(closed.subtasks(), "—");
    }

    #[test]
    fn agents_are_counted_and_listed() {
        let agent = |id: &str, running: bool, background: bool| SubAgent {
            id: id.to_string(),
            kind: "general-purpose".to_string(),
            what: format!("Задача {id}"),
            background,
            running,
            started: 400,
            updated: 900,
            transcript: None,
        };
        let mut working = row(Status::Working, false);
        working.session.bg = 2;
        // By hook events one agent is running, but the files already show three.
        working.session.subagents = 1;
        working.session.agents = (1..=6)
            .map(|n| agent(&n.to_string(), n != 2, true))
            .collect();
        assert_eq!(working.subtasks(), "— а5");
        let lines = working.agent_lines(1000);
        assert_eq!(lines.len(), AGENT_LINES);
        assert_eq!(lines[0], "● general-purpose: Задача 1 · 10м");
        assert_eq!(lines[3], "… ещё агентов: 2");
        let finished = agent("x", false, false);
        assert_eq!(
            agent_text(&finished, 1000),
            "✓ general-purpose: Задача x · 8м"
        );

        // Without background agents the background tasks are something else, shown apart.
        working.session.agents = vec![agent("f", true, false)];
        assert_eq!(working.subtasks(), "— а1 ф2");
        let fields = details(&working, 1000);
        let listed: Vec<&str> = fields
            .iter()
            .skip_while(|field| field.key != "агенты")
            .map(|field| field.value.as_str())
            .collect();
        assert_eq!(
            listed,
            ["работают 1 из 1", "● general-purpose: Задача f · 10м"]
        );
    }

    #[test]
    fn active_session_is_not_accepted_without_force() {
        let mut working = row(Status::Working, false);
        assert_eq!(
            accept(&mut working, 1000, false).ok(),
            Some(Accepted::StillActive)
        );
        assert!(!working.session.accepted);
        // A session closed in the middle of work is no longer active: it is accepted without
        // confirmation.
        assert!(!row(Status::Working, true).is_active());
        assert!(!row(Status::Done, false).is_active());
    }

    #[test]
    fn default_order_is_attention_then_work_then_done() {
        let mut rows = vec![
            row(Status::Done, false),
            row(Status::Idle, false),
            row(Status::Working, false),
            row(Status::Error, false),
            row(Status::Waiting, false),
        ];
        sort_rows(&mut rows, Sort::default());
        let order: Vec<View> = rows.iter().map(|row| row.view).collect();
        assert_eq!(
            order,
            [View::Wait, View::Err, View::Work, View::Idle, View::Done]
        );
    }

    #[test]
    fn rows_sort_by_each_field() {
        let named = |agent: &str, task: &str, place: &str, updated: i64, status: Status| {
            let mut row = row(status, false);
            row.session.agent = agent.to_string();
            row.session.task = task.to_string();
            row.session.place = place.to_string();
            row.session.updated = updated;
            row
        };
        let rows = vec![
            named("codex", "trading", "zellij:dev#10", 900, Status::Working),
            named("claude", "site-31", "zellij:dev#9", 700, Status::Done),
            named("claude", "Nbx-142", "vscode", 950, Status::Waiting),
            named("gemini", "site-31", "zellij:dev#2", 800, Status::Working),
        ];
        let tasks = |key: SortKey, reversed: bool| -> Vec<String> {
            let mut sorted = rows.clone();
            sort_rows(&mut sorted, Sort { key, reversed });
            sorted
                .iter()
                .map(|row| format!("{}@{}", row.session.task, row.session.place))
                .collect()
        };
        assert_eq!(
            tasks(SortKey::Status, false),
            [
                "Nbx-142@vscode",
                "site-31@zellij:dev#2",
                "trading@zellij:dev#10",
                "site-31@zellij:dev#9"
            ]
        );
        // By agent; within one agent, by status.
        assert_eq!(
            tasks(SortKey::Agent, false),
            [
                "Nbx-142@vscode",
                "site-31@zellij:dev#9",
                "trading@zellij:dev#10",
                "site-31@zellij:dev#2"
            ]
        );
        // By task, ignoring case.
        assert_eq!(
            tasks(SortKey::Task, false),
            [
                "Nbx-142@vscode",
                "site-31@zellij:dev#2",
                "site-31@zellij:dev#9",
                "trading@zellij:dev#10"
            ]
        );
        // By place: pane numbers as numbers, places outside zellij after them.
        assert_eq!(
            tasks(SortKey::Place, false),
            [
                "site-31@zellij:dev#2",
                "site-31@zellij:dev#9",
                "trading@zellij:dev#10",
                "Nbx-142@vscode"
            ]
        );
        // By age: the most recent event first; in reverse order, the oldest.
        assert_eq!(tasks(SortKey::Age, false)[0], "Nbx-142@vscode");
        assert_eq!(tasks(SortKey::Age, true)[0], "site-31@zellij:dev#9");
        assert_eq!(
            Sort {
                key: SortKey::Age,
                reversed: true
            }
            .label(),
            "возраст ▼"
        );
        assert_eq!(SortKey::Age.next(), SortKey::Status);
    }

    #[test]
    fn quiet_row_is_settled_by_its_processes() {
        // It was working and went silent 40 minutes ago.
        let quiet = || {
            let mut row = row(Status::Working, false);
            row.session.updated = 1000;
            Row::new(row.path, row.session, 1000 + 40 * 60, 30)
        };
        let now = 1000 + 40 * 60;
        assert_eq!(quiet().view, View::Quiet);

        let mut command = quiet();
        command.settle(
            &Activity::Command {
                text: "cargo test".to_string(),
                since: now - 42 * 60,
            },
            now,
        );
        assert_eq!(command.view, View::Work);
        assert_eq!(
            command.what(),
            "команда 42м: cargo test · Починить импорт цен"
        );
        assert!(command.is_active());

        let mut gone = quiet();
        gone.settle(&Activity::Gone, now);
        assert_eq!(gone.view, View::Lost);
        assert_eq!(gone.what(), "агент закрыт · Починить импорт цен");
        assert!(
            !gone.is_active(),
            "строку закрытого агента убирают без подтверждения"
        );

        let mut stuck = quiet();
        stuck.settle(&Activity::Stuck, now);
        assert_eq!(stuck.view, View::Stuck);
        assert_eq!(stuck.view.label(), "? завис");

        let mut unknown = quiet();
        unknown.settle(&Activity::Unknown, now);
        assert_eq!(unknown.view.label(), "? молчит");

        let counts = Counts::of([&command, &gone, &stuck, &unknown]);
        assert_eq!(
            counts.line(),
            "ждут тебя: 2 · работают: 1 · молчат: 1 · готово: 0"
        );

        // The check leaves rows that are not quiet alone.
        let mut working = row(Status::Working, false);
        working.settle(&Activity::Gone, now);
        assert_eq!(working.view, View::Work);
    }

    #[test]
    fn row_waiting_for_background_work_shows_it() {
        // The reply is finished, and the turn waits for a background command.
        let paused = || {
            let mut row = row(Status::Working, false);
            row.session.awaiting = Some(1000);
            row.session.held = 1;
            row.session.detail = "Full checks".to_string();
            Row::new(row.path, row.session, 1000 + 40 * 60, 30)
        };
        let now = 1000 + 40 * 60;
        assert_eq!(paused().view, View::Background);
        assert_eq!(paused().view.label(), "◐ в фоне");
        assert_eq!(paused().what(), "Full checks · Починить импорт цен");

        let mut command = paused();
        command.settle(
            &Activity::Command {
                text: "make test".to_string(),
                since: now - 4 * 60,
            },
            now,
        );
        assert_eq!(command.view, View::Background);
        assert!(command.what().starts_with("команда 4м: make test"));

        let mut gone = paused();
        gone.settle(&Activity::Gone, now);
        assert_eq!(gone.view, View::Lost);

        // The agent is alive with no commands: the turn waits for agents or a monitor, and
        // stays so.
        let mut other = paused();
        other.settle(&Activity::Stuck, now);
        assert_eq!(other.view, View::Background);

        let counts = Counts::of([&command, &other]);
        assert_eq!(counts.working, 2, "в фоне — тоже работа");
    }

    /// Whoever goes by the journal gets all of it or none; for a person to look at, what reads is
    /// good enough.
    #[test]
    fn a_journal_with_a_damaged_line_is_not_read_in_part() {
        let dir = std::env::temp_dir().join(format!("disp-journal-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("directory");
        let paths = Paths {
            sessions: dir.join("sessions"),
            conf_file: dir.join("env"),
            state_dir: dir.clone(),
        };
        let line = |ts: i64, from: &str| {
            format!(r#"{{"ts":{ts},"agent":"claude","sid":"a","from":"{from}","to":"done"}}"#)
        };
        let read = |text: &[u8]| {
            fs::write(paths.events(), text).expect("journal");
            let strict = read_journal(&paths).map(|all| all.len()).map_err(|err| err.to_string());
            (strict, journal(&paths, 10).len())
        };
        assert_eq!(read_journal(&paths).map(|all| all.len()).ok(), Some(0));
        let good = line(1, "new");
        assert_eq!(read(format!("{good}\n\n{good}\n").as_bytes()), (Ok(2), 2));
        let wrong = |at: usize| Err(format!("line {at} is not an entry"));
        let cut = &good[..good.len() - 1];
        assert_eq!(read(format!("{cut}\n{good}\n").as_bytes()), (wrong(1), 1));
        assert_eq!(read(format!("{good}\n{cut}").as_bytes()), (wrong(2), 1));
        assert_eq!(read(&[good.as_bytes(), b"\n\xff\n"].concat()), (wrong(2), 1));
        // Each field tells something that counts.
        for bad in [line(0, "new"), line(1, ""), good.replace("claude", "")] {
            assert_eq!(read(format!("{good}\n{bad}\n").as_bytes()), (wrong(2), 2), "{bad}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn counts_group_views() {
        let rows = vec![
            row(Status::Waiting, false),
            row(Status::Error, false),
            row(Status::Working, true),
            row(Status::Done, false),
            row(Status::Working, false),
        ];
        let counts = Counts::of(&rows);
        assert_eq!(
            counts,
            Counts {
                attention: 3,
                done: 1,
                working: 1,
                quiet: 0
            }
        );
        assert_eq!(
            counts.line(),
            "ждут тебя: 3 · работают: 1 · молчат: 0 · готово: 1"
        );
    }
}
