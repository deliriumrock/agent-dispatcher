//! The data model: the record of an agent session and how it looks on the board.
//!
//! The session file format is shared with the bash version: one line of JSON, times in unix
//! seconds.

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::t;

/// The status of a session, as it is stored in the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", from = "String")]
pub enum Status {
    /// The session is open, it has had no tasks.
    #[default]
    Idle,
    /// A turn is going on.
    Working,
    /// The agent waits for a permission or an answer.
    Waiting,
    /// The turn is over.
    Done,
    /// The turn broke off with an error.
    Error,
}

impl From<String> for Status {
    fn from(name: String) -> Self {
        match name.as_str() {
            "working" => Status::Working,
            "waiting" => Status::Waiting,
            "done" => Status::Done,
            "error" => Status::Error,
            _ => Status::Idle,
        }
    }
}

impl Status {
    /// The name of the status in the session file and in the log.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Idle => "idle",
            Status::Working => "working",
            Status::Waiting => "waiting",
            Status::Done => "done",
            Status::Error => "error",
        }
    }
}

/// How a session looks on the board. The order of the variants is the order of the table
/// sorted by status: on top what needs a person, then the working ones, the done ones last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum View {
    /// The agent waits for a person.
    Wait,
    /// The turn broke off with an error.
    Err,
    /// The session was closed in the middle of work.
    Lost,
    /// Listed as working and silent for long, and the processes show that the agent is
    /// alive but runs no commands.
    Stuck,
    /// A turn is going on.
    Work,
    /// The agent finished its answer, but the turn is not over: its background work (a
    /// command, agents, workflows) still goes on, and when it ends the agent goes on with
    /// the turn by itself.
    Background,
    /// Listed as working and silent for long, and there is no way to check what is up with
    /// the agent.
    Quiet,
    /// There have been no tasks.
    Idle,
    /// The turn is over, the result is not accepted.
    Done,
}

impl View {
    /// The short name for `disp ls --json`.
    pub fn key(self) -> &'static str {
        match self {
            View::Wait => "wait",
            View::Err => "err",
            View::Lost => "lost",
            View::Stuck => "stuck",
            View::Done => "done",
            View::Quiet => "quiet",
            View::Work => "work",
            View::Background => "background",
            View::Idle => "idle",
        }
    }

    /// The label in the "STATUS" column: a sign and no more than nine letters.
    pub fn label(self) -> &'static str {
        match self {
            View::Wait => t!("! WAITING", "! ЖДЁТ", "! ЧЕКАЄ"),
            View::Err => t!("x FAILED", "x СБОЙ", "x ЗБІЙ"),
            View::Lost => t!("x LOST", "x ПРЕРВАНА", "x ОБІРВАНА"),
            View::Done => t!("✓ DONE", "✓ ГОТОВО", "✓ ГОТОВО"),
            View::Stuck => t!("? stuck", "? завис", "? завис"),
            View::Quiet => t!("? quiet", "? молчит", "? мовчить"),
            View::Work => t!("● working", "● работает", "● працює"),
            View::Background => t!("◐ bg work", "◐ в фоне", "◐ у фоні"),
            View::Idle => t!("○ idle", "○ простой", "○ простій"),
        }
    }

    /// The SGR color code for a table row.
    pub fn color(self) -> &'static str {
        match self {
            View::Wait => "1;33",
            View::Err | View::Lost => "1;31",
            View::Done => "32",
            View::Stuck => "1;35",
            View::Quiet => "35",
            View::Work => "36",
            View::Background => "34",
            View::Idle => "2",
        }
    }
}

/// The agent process: its number and start time. Process numbers are reused, so a process
/// counts as the same one only if the start time matches too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProcess {
    /// The process number.
    pub pid: u32,
    /// The start time in ticks since system boot: field 22 of `/proc/<pid>/stat`.
    pub start: u64,
}

/// An agent the session started: a Claude Code subagent or a Codex child agent. The sweep
/// (`crate::agents`) keeps the list from the files of the agents themselves.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubAgent {
    /// The agent identifier.
    pub id: String,
    /// The agent type (`general-purpose`, `Explore`); for Codex, its name (`Newton`).
    #[serde(default)]
    pub kind: String,
    /// What it was asked to do: the description for Claude Code, the task name for Codex.
    #[serde(default)]
    pub what: String,
    /// Whether the agent runs in the background: the turn of its parent does not wait for it.
    #[serde(default)]
    pub background: bool,
    /// Whether the agent is working now.
    #[serde(default)]
    pub running: bool,
    /// When the agent was started, unix seconds.
    #[serde(default)]
    pub started: i64,
    /// When the agent last wrote something, unix seconds.
    #[serde(default)]
    pub updated: i64,
    /// The transcript of the agent, when its own events name it (Antigravity CLI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
}

/// A subtask of the session (for Claude Code, the TaskCreated and TaskCompleted events).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subtask {
    /// The text of the subtask.
    #[serde(default, deserialize_with = "nullable")]
    pub s: String,
    /// Whether it is done.
    #[serde(default, deserialize_with = "nullable")]
    pub d: bool,
}

/// The record of an agent session. Unknown fields are kept as they are.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Session {
    /// Which agent runs the session: `claude`, `codex`, `gemini`.
    #[serde(default, deserialize_with = "nullable")]
    pub agent: String,
    /// The session identifier, as the agent reports it.
    pub session_id: String,
    /// The working directory of the session at the last event: the agent moves between
    /// directories.
    #[serde(default, deserialize_with = "nullable")]
    pub cwd: String,
    /// The directory the agent was started in. The task is found by it: it does not change
    /// while the session goes on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// The directory of the project the agent works on now, if it is deeper than the start
    /// directory: the agent was started in a shared directory, but writes files in one of
    /// its subdirectories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The task name: the directory of the project the agent works on, or `DISP_TASK`.
    #[serde(default, deserialize_with = "nullable")]
    pub task: String,
    /// The git branch at the last prompt.
    #[serde(default, deserialize_with = "nullable")]
    pub branch: String,
    /// Where the session runs: `zellij:session#pane`, `vscode`, the terminal name.
    #[serde(default, rename = "where", deserialize_with = "nullable")]
    pub place: String,
    /// The current status.
    #[serde(default, deserialize_with = "nullable")]
    pub status: Status,
    /// A detail of the status: what the agent waits for, which error.
    #[serde(default, deserialize_with = "nullable")]
    pub detail: String,
    /// A short title for the "WHAT" column.
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
    /// Where the title comes from: `agent`, from the agent itself; `name`, set with
    /// `disp name`; no field, from the first prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tsrc: Option<String>,
    /// The last prompt, cut to 300 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    /// The last answer of the agent, cut to 300 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply: Option<String>,
    /// When the session first got into the dispatcher.
    #[serde(default, deserialize_with = "nullable")]
    pub started: i64,
    /// The time of the last event.
    #[serde(default, deserialize_with = "nullable")]
    pub updated: i64,
    /// When the current turn started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started: Option<i64>,
    /// When the last turn ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<i64>,
    /// Whether the session is closed.
    #[serde(default, deserialize_with = "nullable")]
    pub ended: bool,
    /// The reason for closing, as the agent reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<String>,
    /// Whether a person has accepted the result.
    #[serde(default, deserialize_with = "nullable")]
    pub accepted: bool,
    /// When the result was accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_at: Option<i64>,
    /// Subtasks by identifier, in the order they appeared.
    #[serde(default, deserialize_with = "nullable")]
    pub subtasks: IndexMap<String, Subtask>,
    /// How many subagents are working now.
    #[serde(default, deserialize_with = "nullable")]
    pub subagents: i64,
    /// How many background tasks were left after the turn stopped.
    #[serde(default, deserialize_with = "nullable")]
    pub bg: i64,
    /// The session transcript, as the agent named it (`transcript_path`). The end of a
    /// Claude Code transcript shows that the conversation went on in another session
    /// (`crate::handover`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// The agent process, if the hook could find it out: it shows whether the agent is
    /// alive when the session has been silent for long.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<AgentProcess>,
    /// When Claude Code finished its answer while waiting for its background work, agents
    /// or tasks (`held`): the turn is not over yet, Claude Code itself goes on with it. If
    /// the work has ended and it stays silent, the sweep ends the turn (`crate::agents`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting: Option<i64>,
    /// How many background tasks other than agents (commands, monitors, workflows) hold the
    /// turn that waits (`awaiting`). They leave no mark when they end: that they have ended
    /// is seen from Claude Code going on with the turn.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub held: i64,
    /// The agents the session started in the current turn, and those still working.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<SubAgent>,
    /// Permission requests nobody has answered yet, by the thread that asked: the
    /// `agent_id` of a child agent, or an empty key for the session itself. The value is
    /// the detail to show. A child agent of Codex, or a background agent of Claude Code,
    /// asks in the session of its parent, while the parent keeps working or even ends its
    /// turn: the session stays waiting until every thread that asked goes on.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub asks: IndexMap<String, String>,
    /// The session ended its own turn while a request in `asks` was still open, and has
    /// not gone on since: when the last request closes, the session is done rather than
    /// working. Kept apart from `done_at`, since timestamps in whole seconds cannot tell
    /// which of a start and an end in the same second came first.
    #[serde(default, skip_serializing_if = "is_false")]
    pub turn_over: bool,
    /// When the sweep first found no question on the pane of an agy session that waits on
    /// one (`crate::agents`). A second look without it, in a later second and possibly by
    /// another process, ends the wait. Any change of the session clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unseen: Option<i64>,
    /// The identity of the question on the screen that an agy session waits on
    /// (`antigravity::Choice::key`). Two questions with the same words, about two files,
    /// are told apart by it, and Enter goes only to the question that was shown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub question_key: String,
    /// The number of that question: every question the session starts to wait on gets
    /// the next one, the same question asked again included, and keeps it while it stays
    /// open. A "yes" chosen for one request does not answer a later one in the same
    /// words. A record removed (`disp gc`) and made anew counts from the start again, so
    /// a question is told by the start of its record too (`shown_question`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub question_no: u64,
    /// How many times the session has changed state (`hook::step`): every event of a
    /// hook and every change the sweep makes counts, several in one second too. The sweep
    /// compares it to tell whether the record is still the one it looked at.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rev: i64,
    /// The turn in which a thread of `asks` asked, as the hook named it (`turn_id`), by
    /// the thread. Codex reports the end of a child agent to no hook: the sweep closes
    /// the request once the rollout of that thread shows this very turn completed or
    /// aborted (`crate::agents`).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub ask_turns: IndexMap<String, String>,
    /// When the session itself asked for permission (the PermissionRequest of its own
    /// thread), in milliseconds since the epoch; kept while that request (`asks[""]`) is
    /// open. The sweep takes the request as answered once the agent reports, after this
    /// moment, that it works again (`crate::agents`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_ms: Option<i64>,
    /// The Bash command that request of Claude Code asks to run, as its digest
    /// (`crate::procs::command_digest`); kept with `asked_ms`, `None` for a request for
    /// another tool. The sweep takes the request as answered once that very command starts
    /// (`crate::agents`), not another one of the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_command: Option<String>,
    /// The turn the session's own agent is in, as its hooks name it (`turn_id`, Codex).
    /// Codex runs no hook when a turn ends with an error, such as a spent usage limit:
    /// the sweep ends this turn once the rollout shows it ended (`crate::agents`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub turn_id: String,
    /// The container the session runs in (the start of its identifier), if the observer
    /// (`crate::observe`) tracks it rather than the hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// Fields this version does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Session {
    /// What tells the question on the screen that this session waits on from any other:
    /// the start of the record, the number of the question and its key (`started`,
    /// `question_no`, `question_key`); empty without one. A list hands it to
    /// `panes::approve` as the question its row showed.
    ///
    /// `disp gc` removes a record only a second or more after its last change, so a
    /// record made anew in its place starts later than any question of the removed one
    /// was seen, and its questions are not taken for those.
    pub fn shown_question(&self) -> String {
        if self.question_key.is_empty() {
            String::new()
        } else {
            format!(
                "{}.{}#{}",
                self.started, self.question_no, self.question_key
            )
        }
    }

    /// The short identifier for the table and the commands.
    pub fn short_id(&self) -> String {
        short_id(&self.session_id)
    }

    /// The task label: the name, and for a branch other than the main one, `name@branch`.
    pub fn label(&self) -> String {
        task_label(&self.task, &self.branch)
    }

    /// The last thing known about the work of the session: its event or the record of its
    /// working agent. Codex child agents send no hooks to the session, yet work goes on.
    pub fn last_activity(&self) -> i64 {
        self.agents
            .iter()
            .filter(|agent| agent.running)
            .map(|agent| agent.updated)
            .fold(self.updated, i64::max)
    }

    /// The view on the board at the moment `now`; `stale_min` is after how many minutes of
    /// silence a working session counts as silent. The process check (`crate::procs`) tells
    /// what is really up with it.
    pub fn view(&self, now: i64, stale_min: i64) -> View {
        match self.status {
            Status::Waiting => View::Wait,
            Status::Error => View::Err,
            Status::Done => View::Done,
            Status::Working if self.ended => View::Lost,
            // The turn waits for background work: silence here is no sign of trouble. If
            // the work does not end, the sweep ends the turn (`crate::agents`).
            Status::Working if self.awaiting.is_some() => View::Background,
            Status::Working if now - self.last_activity() > stale_min * 60 => View::Quiet,
            Status::Working => View::Work,
            Status::Idle => View::Idle,
        }
    }
}

/// The short identifier: the last six letters and digits of the session identifier.
/// The tail, not the start: UUIDv7 values share a time prefix.
pub fn short_id(session_id: &str) -> String {
    let clean: Vec<char> = session_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    clean[clean.len().saturating_sub(6)..].iter().collect()
}

/// The task label: the name, and for a branch other than the main one, `name@branch`.
pub fn task_label(task: &str, branch: &str) -> String {
    if !branch.is_empty() && branch != task && branch != "main" && branch != "master" {
        format!("{task}@{branch}")
    } else {
        task.to_string()
    }
}

/// Reads a field, taking `null` as the default value: another tool may have written the file.
fn nullable<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Zero is not written to the file: the counter field appears only when it is not empty.
fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// A counter that has not counted anything is not written to the file.
fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// A flag is written to the file only while it is set.
fn is_false(value: &bool) -> bool {
    !value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_id_takes_the_tail() {
        assert_eq!(short_id("aaaaaaaa-1111-4111-8111-00000000a1b2"), "00a1b2");
        assert_eq!(short_id("019a0000-0000-7000-8000-0000000C0DE1"), "0c0de1");
        assert_eq!(short_id("gemini-session-d4"), "siond4");
        assert_eq!(short_id("x"), "x");
    }

    #[test]
    fn label_hides_default_branches() {
        assert_eq!(task_label("site-31", "main"), "site-31");
        assert_eq!(task_label("nbx-142", "nbx-142"), "nbx-142");
        assert_eq!(task_label("trading-system", "dev"), "trading-system@dev");
    }

    #[test]
    fn reads_a_file_written_by_the_bash_version() {
        let line = r#"{"agent":"codex","session_id":"s1","where":"vscode","status":"waiting",
            "detail":null,"subtasks":{"1":{"s":"Шаг 1","d":true}},"future_field":7}"#;
        let session: Session = serde_json::from_str(line).unwrap_or_default();
        assert_eq!(session.place, "vscode");
        assert_eq!(session.status, Status::Waiting);
        assert_eq!(session.detail, "");
        assert_eq!(session.subtasks.get("1").map(|task| task.d), Some(true));
        assert_eq!(session.extra.get("future_field"), Some(&Value::from(7)));
    }

    #[test]
    fn status_labels_fit_their_column_in_every_language() {
        use crate::i18n::{Lang, scoped};
        let views = [
            View::Wait,
            View::Err,
            View::Lost,
            View::Stuck,
            View::Work,
            View::Background,
            View::Quiet,
            View::Idle,
            View::Done,
        ];
        for lang in Lang::ALL {
            let _lang = scoped(lang);
            for view in views {
                let label = view.label();
                assert!(crate::text::width(label) <= 10, "{lang:?}: {label}");
            }
        }
    }

    #[test]
    fn view_follows_status_and_silence() {
        let mut session = Session {
            status: Status::Working,
            updated: 1000,
            ..Session::default()
        };
        assert_eq!(session.view(1000 + 29 * 60, 30), View::Work);
        assert_eq!(session.view(1000 + 31 * 60, 30), View::Quiet);
        // The turn waits for background work: in the background, however long it is silent.
        session.awaiting = Some(1000);
        assert_eq!(session.view(1001, 30), View::Background);
        assert_eq!(session.view(1000 + 31 * 60, 30), View::Background);
        session.ended = true;
        assert_eq!(session.view(1001, 30), View::Lost);
    }
}
