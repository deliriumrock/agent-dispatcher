//! Takes in the events of the agents' hooks: `disp hook <agent>`.
//!
//! The hook never gets in the way of the agent: the exit code is always 0, nothing is
//! written to stdout (Gemini CLI expects JSON there and gets an empty object), errors go to
//! `hook.log`.
//! Antigravity CLI gets nothing at all: it reads `{}` on `PreToolUse` as a refusal.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::parent_id;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;

use chrono::Local;
use serde_json::{Map, Value};

use crate::agents;
use crate::antigravity;
use crate::config::{self, Paths, Settings};
use crate::detect;
use crate::error::Result;
use crate::model::{AgentProcess, Session, Status, Subtask, task_label};
use crate::notify::{self, Note};
use crate::panes;
use crate::procs;
use crate::store::{self, JournalEvent, Store};
use crate::text::{clip, dur, oneline, value_text};
use crate::{t, tr};

/// The types of agent notifications that mean "waiting for a person".
const WAITING_NOTICES: [&str; 5] = [
    "permission_prompt",
    "elicitation_dialog",
    "elicitation_url_dialog",
    "agent_needs_input",
    "toolpermission",
];
/// The reasons for closing a session that count as an explicit exit.
const EXPLICIT_EXITS: [&str; 3] = ["prompt_input_exit", "logout", "exit"];

/// What a hook event means for the state of the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The session opened.
    Start,
    /// The user sent a prompt: a turn started.
    Prompt,
    /// The agent ran a tool.
    Tool,
    /// The agent asked for permission.
    Ask,
    /// A notification of the agent (waiting for input, idle).
    Notice,
    /// A subtask was created.
    TaskNew,
    /// A subtask was done.
    TaskDone,
    /// A subagent started.
    SubagentUp,
    /// A subagent finished.
    SubagentDown,
    /// The turn is over.
    Stop,
    /// The turn broke off with an error.
    Fail,
    /// The user interrupted the turn.
    Interrupt,
    /// The session closed.
    End,
    /// The pane of the session shows a question for it: payload `question`, the detail
    /// to show. No hook reports this; the sweep reads it from the screen of agy, which
    /// tells its hooks nothing of its questions (`crate::agents`).
    Asked,
    /// The question seen on the pane is gone from it.
    Answered,
}

impl Action {
    /// The action for the name of a hook event; `None`: the event is of no interest to the
    /// dispatcher.
    pub fn from_event(name: &str) -> Option<Self> {
        Some(match name {
            "SessionStart" => Action::Start,
            "UserPromptSubmit" | "BeforeAgent" => Action::Prompt,
            "PostToolUse" | "PostToolUseFailure" | "PostToolBatch" | "AfterTool" => Action::Tool,
            "PermissionRequest" => Action::Ask,
            "Notification" => Action::Notice,
            "TaskCreated" => Action::TaskNew,
            "TaskCompleted" => Action::TaskDone,
            "SubagentStart" => Action::SubagentUp,
            "SubagentStop" => Action::SubagentDown,
            "Stop" | "AfterAgent" => Action::Stop,
            "StopFailure" => Action::Fail,
            "Interrupt" => Action::Interrupt,
            "SessionEnd" => Action::End,
            _ => return None,
        })
    }
}

/// The circumstances of an event that are not in its data.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// The agent.
    pub agent: String,
    /// The ID of the session.
    pub sid: String,
    /// The working directory at the time of the event.
    pub cwd: String,
    /// The directory the agent was started in; the session remembers it once.
    pub root: String,
    /// The project directory the agent moved to on this event.
    pub project: Option<String>,
    /// The name of the task; empty if it was not looked up on this event.
    pub task: String,
    /// The git branch; it counts only with `fresh`.
    pub branch: String,
    /// Whether the task and the branch were looked up on this event.
    pub fresh: bool,
    /// Where the session runs.
    pub place: String,
    /// The current time.
    pub now: i64,
    /// The current time in milliseconds, when this step took it (a hook does); `None`
    /// counts as `now` in whole seconds.
    pub now_ms: Option<i64>,
    /// The shortest turn whose end is worth a notification.
    pub notify_min_sec: i64,
    /// Whether to accept a finished session on an explicit exit.
    pub auto_ok_on_exit: bool,
    /// The title the agent itself gave the session.
    pub agent_title: Option<String>,
    /// The process of the agent, if it could be found on this event.
    pub process: Option<AgentProcess>,
    /// The transcript of the session from the event (`transcript_path`), if the agent named it.
    pub transcript: String,
    /// How many background agents of Claude Code still work at the end of the turn
    /// (`agents::waiting_for`).
    pub waiting_agents: usize,
}

/// The result of handling an event.
#[derive(Clone, Debug)]
pub struct Outcome {
    /// The new state of the session.
    pub state: Session,
    /// The notification, if one is needed.
    pub note: Option<Note>,
    /// The journal entry, if the status changed.
    pub event: Option<JournalEvent>,
}

/// The state transition: the previous record of the session, the data of the event and the
/// action give the new record. The function is pure: it reads and writes nothing.
pub fn step(
    old: Option<&Session>,
    payload: &Map<String, Value>,
    action: Action,
    ctx: &Context,
) -> Outcome {
    let from = old.map_or("new", |session| session.status.as_str());
    let mut s = old.cloned().unwrap_or_default();
    s.agent = ctx.agent.clone();
    s.session_id = ctx.sid.clone();
    if !ctx.cwd.is_empty() {
        s.cwd = ctx.cwd.clone();
    }
    if s.root.is_none() && !ctx.root.is_empty() {
        s.root = Some(ctx.root.clone());
    }
    if let Some(project) = &ctx.project {
        s.project = Some(project.clone());
    }
    if !ctx.task.is_empty() {
        s.task = ctx.task.clone();
    }
    if ctx.fresh {
        s.branch = ctx.branch.clone();
    }
    s.place = ctx.place.clone();
    // An event of agy whose hook did not find its agy drops the recorded one: an agy that
    // has exited since must not close the session this event shows to be alive.
    if ctx.process.is_some() || ctx.agent == antigravity::AGENT {
        s.process = ctx.process;
    }
    if s.started == 0 {
        s.started = ctx.now;
    }
    s.updated = ctx.now;
    s.ended = false;
    s.rev = s.rev.wrapping_add(1);

    // A turn that waited for background work went on or ended: there is nothing left to wait
    // for. Tools and subagents do not end the wait: they are the work of the same agents. Nor
    // does the idle reminder: while background work goes on, Claude Code waits for input, but
    // it goes on with the turn by itself.
    let paused = s.awaiting.is_some();
    let idle_notice =
        action == Action::Notice && text_of(payload, &["notification_type"]) == "idle_prompt";
    // A question on the screen stops the turn for a while, but the background work it
    // waits for goes on.
    if !matches!(
        action,
        Action::Tool
            | Action::SubagentUp
            | Action::SubagentDown
            | Action::TaskNew
            | Action::TaskDone
            | Action::Asked
            | Action::Answered
    ) && !idle_notice
    {
        s.awaiting = None;
        s.held = 0;
    }
    // The thread behind the event: the `agent_id` of a child agent, or empty for the
    // session itself.
    let thread = text_of(payload, &["agent_id"]);
    // The rollout and the turn of the session's own agent: Codex names both in every hook
    // of its own thread, while a hook of a child agent names the child's rollout and turn.
    // The sweep reads that rollout for the end of that turn, so the two stay a pair. A
    // prompt without a turn starts one whose name is not known.
    if thread.is_empty() {
        if !ctx.transcript.is_empty() {
            s.transcript = Some(ctx.transcript.clone());
        }
        let turn = text_of(payload, &["turn_id"]);
        if !turn.is_empty() {
            s.turn_id = turn;
        } else if action == Action::Prompt {
            s.turn_id.clear();
        }
    }
    // The turn ended in failure, by interrupt or with the session: nobody waits for an
    // answer any more.
    if matches!(action, Action::Fail | Action::Interrupt | Action::End) {
        s.asks.clear();
    }
    // The session itself goes on: a turn it ended while a child agent waited is no longer
    // its last word. A request from the agent itself continues the turn, too.
    if action == Action::Prompt
        || (thread.is_empty()
            && matches!(
                action,
                Action::Tool | Action::Ask | Action::Asked | Action::Answered
            ))
        || s.asks.is_empty()
    {
        s.turn_over = false;
    }
    let label = task_label(&s.task, &s.branch);
    let who = match ctx.agent.as_str() {
        "claude" => "Claude",
        "codex" => "Codex",
        "gemini" => "Gemini",
        antigravity::AGENT => "Antigravity",
        other => other,
    };
    let place = &ctx.place;
    let before = s.status;
    let title_before = s.title.clone();
    let mut note_text = None;

    match action {
        Action::Start => {}
        Action::Prompt => {
            let prompt = oneline(&text_of(payload, &["prompt"]));
            // A request that is not from a person: this is how Claude Code goes on with the
            // turn by itself when its background work has ended, with a task notification.
            let system = text_of(payload, &["origin"]) == "system"
                || prompt.starts_with("<task-notification>");
            let session_title = text_of(payload, &["session_title"]);
            if !session_title.is_empty() {
                s.title = clip(&oneline(&session_title), 80);
            } else if s.title.is_empty() && !system {
                s.title = clip(&prompt, 80);
            }
            if !system {
                s.last_prompt = Some(clip(&prompt, 300));
            }
            // A request that is not from a person in the middle of a turn (one that waited for
            // background work, was already continued by it, or was started by a new request of
            // a person) continues the turn rather than starting it anew: the time of the turn
            // and the notification of its end count from the request of the person. There can
            // be several background tasks, and each sends a notification of its own. With no
            // turn going on, even such a request starts a new one.
            let active = matches!(before, Status::Working | Status::Waiting);
            if !(system && active && s.turn_started.is_some()) {
                s.turn_started = Some(ctx.now);
            }
            // A person typed the request, so they are at the keyboard and no question is
            // left open. A request from the agent itself leaves a child agent asking.
            if !system {
                s.asks.clear();
            }
            s.accepted = false;
            s.bg = 0;
            match s.asks.values().last() {
                Some(asked) => s.detail = asked.clone(),
                None => {
                    s.status = Status::Working;
                    s.detail.clear();
                }
            }
        }
        Action::Tool => {
            // A tool of a background child agent does not revive an ended turn, neither a
            // finished one nor a failed one: the failure stays in sight until the session
            // itself goes on.
            let own_tool = thread.is_empty();
            // A tool ran, so the thread that ran it got its answer. Another thread may
            // still be waiting for one.
            let answered = s.asks.shift_remove(&thread).is_some();
            if let Some(asked) = s.asks.values().last() {
                s.detail = asked.clone();
            } else if answered && !own_tool && before == Status::Waiting {
                go_on(&mut s);
            } else if matches!(before, Status::Waiting | Status::Idle)
                || (matches!(before, Status::Done | Status::Error) && own_tool)
            {
                s.status = Status::Working;
                s.detail.clear();
            }
            // Claude Code itself works again: the turn that waited for agents went on.
            if own_tool {
                s.awaiting = None;
            }
        }
        Action::Ask => {
            let tool = pick(payload, &["tool_name"]).map_or_else(|| "?".to_string(), value_text);
            let tool = clip(&oneline(&tool), 40);
            let detail = if thread.is_empty() {
                tr!("permission: {tool}", "разрешение: {tool}", "дозвіл: {tool}")
            } else {
                let name = asker_name(&s, &thread, payload);
                tr!(
                    "permission for {name}: {tool}",
                    "разрешение для {name}: {tool}",
                    "дозвіл для {name}: {tool}"
                )
            };
            if before != Status::Waiting {
                note_text = Some(waiting_note(&label, who, &detail, place));
            }
            // A child agent that asks after the session ended its turn does not start a
            // new one: the session is done again once the child goes on.
            if !thread.is_empty() && matches!(before, Status::Done | Status::Error | Status::Idle) {
                s.turn_over = true;
            }
            s.asks.insert(thread.clone(), detail.clone());
            if thread.is_empty() {
                s.asked_ms = Some(ctx.now_ms.unwrap_or(ctx.now.saturating_mul(1000)));
                s.asked_command = payload
                    .get("tool_input")
                    .and_then(|input| input.get("command"))
                    .and_then(Value::as_str)
                    .filter(|_| text_of(payload, &["tool_name"]) == "Bash")
                    .map(crate::procs::command_digest);
            }
            match text_of(payload, &["turn_id"]) {
                turn if turn.is_empty() => s.ask_turns.shift_remove(&thread),
                turn => s.ask_turns.insert(thread.clone(), turn),
            };
            s.status = Status::Waiting;
            s.detail = detail;
            s.accepted = false;
        }
        Action::Asked => {
            let detail = clip(&oneline(&text_of(payload, &["question"])), 80);
            let key = text_of(payload, &["key"]);
            // Another question in place of the one shown is news as well, even in the
            // same words: about another file, say. Each gets a number of its own.
            if before != Status::Waiting || s.detail != detail || s.question_key != key {
                note_text = Some(waiting_note(&label, who, &detail, place));
                s.question_no = s.question_no.wrapping_add(1);
            }
            s.asks.insert(String::new(), detail.clone());
            s.status = Status::Waiting;
            s.detail = detail;
            s.question_key = key;
            s.accepted = false;
        }
        Action::Answered => {
            s.asks.shift_remove("");
            match s.asks.values().last() {
                Some(asked) => s.detail = asked.clone(),
                None if before == Status::Waiting => {
                    s.status = Status::Working;
                    s.detail.clear();
                }
                None => {}
            }
        }
        Action::Notice => {
            let kind = text_of(payload, &["notification_type"]);
            let message = pick(payload, &["message"]).map_or_else(|| kind.clone(), value_text);
            let detail = clip(&oneline(&message), 80);
            let asks_human = WAITING_NOTICES
                .iter()
                .any(|known| kind.eq_ignore_ascii_case(known));
            if asks_human || (kind.is_empty() && before == Status::Working) {
                if before != Status::Waiting {
                    note_text = Some(waiting_note(&label, who, &detail, place));
                    s.detail = detail;
                }
                s.status = Status::Waiting;
                s.accepted = false;
            } else if kind == "idle_prompt" && before == Status::Working && !paused {
                s.status = Status::Done;
                s.done_at = Some(ctx.now);
                s.detail.clear();
                s.accepted = false;
            }
        }
        Action::TaskNew => {
            if let Some(id) = pick(payload, &["task_id"]).map(value_text) {
                let subject = clip(&oneline(&text_of(payload, &["task_subject"])), 80);
                s.subtasks.insert(
                    id,
                    Subtask {
                        s: subject,
                        d: false,
                    },
                );
            }
        }
        Action::TaskDone => {
            if let Some(id) = pick(payload, &["task_id"]).map(value_text) {
                let subject = match s.subtasks.get(&id) {
                    Some(known) => known.s.clone(),
                    None => text_of(payload, &["task_subject"]),
                };
                s.subtasks.insert(
                    id,
                    Subtask {
                        s: clip(&oneline(&subject), 80),
                        d: true,
                    },
                );
            }
        }
        Action::SubagentUp => s.subagents += 1,
        Action::SubagentDown => {
            s.subagents = (s.subagents - 1).max(0);
            // A child agent that ended its turn is not waiting for an answer.
            if s.asks.shift_remove(&thread).is_some() {
                match s.asks.values().last() {
                    Some(asked) => s.detail = asked.clone(),
                    None if before == Status::Waiting => go_on(&mut s),
                    None => {}
                }
            }
        }
        Action::Stop => {
            let lasted = ctx.now - s.turn_started.unwrap_or(ctx.now);
            let background = match payload.get("background_tasks") {
                Some(Value::Array(tasks)) => tasks.len() as i64,
                Some(Value::Number(count)) => count
                    .as_i64()
                    .or_else(|| count.as_f64().map(|value| value as i64))
                    .unwrap_or(0),
                _ => 0,
            };
            let reply = oneline(&text_of(
                payload,
                &["last_assistant_message", "prompt_response"],
            ));
            if !reply.is_empty() {
                s.last_reply = Some(clip(&reply, 300));
            }
            s.detail.clear();
            s.bg = background;
            s.subagents = 0;
            // The session ended its turn, so it does not wait for an answer itself.
            s.asks.shift_remove("");
            let held = held_tasks(payload);
            let holding = ctx.waiting_agents > 0 || !held.is_empty();
            if holding {
                // Claude Code waits for its background work and goes on with the turn by itself
                // once it ends: the turn is not over, and it is too early to report its end.
                s.status = Status::Working;
                s.awaiting = Some(ctx.now);
                s.held = i64::try_from(held.len()).unwrap_or(i64::MAX);
                if let Some(first) = held.first() {
                    s.detail = clip(&oneline(first), 80);
                }
            }
            if let Some(asked) = s.asks.values().last() {
                // A child agent still waits for an answer: the session waits with it. The
                // turn of the session itself is over unless it holds for background work,
                // and the session is done once the child agent goes on.
                s.status = Status::Waiting;
                s.detail = asked.clone();
                s.turn_over = !holding;
                if !holding {
                    s.done_at = Some(ctx.now);
                }
            } else if !holding {
                s.status = Status::Done;
                s.done_at = Some(ctx.now);
                s.accepted = false;
            }
            if s.status == Status::Done && lasted >= ctx.notify_min_sec {
                let in_background = if background > 0 {
                    tr!(
                        " · in background: {background}",
                        " · в фоне: {background}",
                        " · у фоні: {background}"
                    )
                } else {
                    String::new()
                };
                let took = dur(lasted);
                note_text = Some(tr!(
                    "✅ {label} · {who} finished the turn ({took}){in_background} · {place}",
                    "✅ {label} · {who} закончил ход ({took}){in_background} · {place}",
                    "✅ {label} · {who} завершив хід ({took}){in_background} · {place}"
                ));
            }
        }
        Action::Fail => {
            let reason = pick(payload, &["error", "message", "reason"])
                .map_or_else(|| tr!("failure", "сбой", "збій"), value_text);
            let detail = clip(&oneline(&reason), 80);
            note_text = Some(format!("⛔ {label} · {who}: {detail} · {place}"));
            s.status = Status::Error;
            s.done_at = Some(ctx.now);
            s.detail = detail;
            s.accepted = false;
        }
        Action::Interrupt => {
            // The user is at the keyboard, so no notification is needed,
            // but the row stays in the list until it is accepted explicitly.
            if matches!(before, Status::Working | Status::Waiting) {
                s.status = Status::Done;
                s.done_at = Some(ctx.now);
                s.detail = tr!("turn interrupted", "ход прерван", "хід перервано");
                s.subagents = 0;
                s.accepted = false;
            }
        }
        Action::End => {
            let reason = text_of(payload, &["reason"]);
            if ctx.auto_ok_on_exit
                && s.status == Status::Done
                && EXPLICIT_EXITS.contains(&reason.as_str())
            {
                s.accepted = true;
                s.accepted_at = Some(ctx.now);
            }
            s.ended = true;
            s.end_reason = Some(reason);
        }
    }

    if let Some(title) = ctx.agent_title.as_deref().filter(|title| !title.is_empty())
        && s.tsrc.as_deref() != Some("name")
    {
        s.title = clip(&oneline(title), 80);
        s.tsrc = Some("agent".to_string());
    }

    // The key of a question on the screen goes with the session's own request.
    if !s.asks.contains_key("") {
        s.question_key.clear();
    }
    // A look that missed the question on the screen (`Session::unseen`) still counts
    // while that very question stays open: an event of a child agent leaves it as it is,
    // so the next look without the question ends it. A look that saw the question, or
    // anything that closed it, starts the count anew.
    let same_question = old.is_some_and(|old| {
        old.asks.contains_key("") && s.asks.contains_key("") && old.question_key == s.question_key
    });
    if action == Action::Asked || !same_question {
        s.unseen = None;
    }
    s.ask_turns.retain(|thread, _| s.asks.contains_key(thread));
    if !s.asks.contains_key("") {
        s.asked_ms = None;
        s.asked_command = None;
    }
    let ended = action == Action::End;
    let event = (from != s.status.as_str() || ended).then(|| JournalEvent {
        ts: ctx.now,
        agent: ctx.agent.clone(),
        sid: ctx.sid.clone(),
        task: label.clone(),
        place: ctx.place.clone(),
        from: from.to_string(),
        to: if ended {
            "ended".to_string()
        } else {
            s.status.as_str().to_string()
        },
    });
    let note = note_text.map(|text| Note {
        text,
        title: title_before,
    });
    Outcome {
        state: s,
        note,
        event,
    }
}

/// The notification "the agent is waiting for you".
fn waiting_note(label: &str, who: &str, detail: &str, place: &str) -> String {
    tr!(
        "✋ {label} · {who} is waiting for you · {detail} · {place}",
        "✋ {label} · {who} ждёт тебя · {detail} · {place}",
        "✋ {label} · {who} чекає на тебе · {detail} · {place}"
    )
}

/// The last open permission request of a child agent got its answer: the session goes
/// on as it would have without the request. It is done if its own turn ended while the
/// child agent waited and it has not gone on since (`Session::turn_over`), and working
/// otherwise.
fn go_on(s: &mut Session) {
    s.status = if s.turn_over {
        Status::Done
    } else {
        Status::Working
    };
    s.turn_over = false;
    s.detail.clear();
}

/// What to call the child agent that asks for permission: its name from the list of the
/// session agents (`Newton` for Codex, the agent type for Claude Code), else the role the
/// agent reports, else just "an agent".
fn asker_name(s: &Session, thread: &str, payload: &Map<String, Value>) -> String {
    let known = s
        .agents
        .iter()
        .find(|agent| agent.id == thread)
        .map(|agent| agent.kind.clone());
    let role = text_of(payload, &["agent_type"]);
    let name = known
        .filter(|name| !name.is_empty())
        .or_else(|| (!role.is_empty() && role != "default").then_some(role))
        .unwrap_or_else(|| tr!("an agent", "агента", "агента"));
    clip(&oneline(&name), 30)
}

/// The first of the fields of the event that is set (not `null` and not `false`).
fn pick<'a>(payload: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|key| payload.get(*key))
        .find(|value| !matches!(value, Value::Null | Value::Bool(false)))
}

/// The background tasks from the event at the end of a turn that hold the turn: the
/// description of each.
///
/// Claude Code lists in `background_tasks` all the background work of the session that goes
/// on: when it ends, Claude Code goes on with the turn by itself. The agents among it
/// (`type: subagent`) are left out here: their files decide whether they hold the turn
/// (`crate::agents::waiting_for`). A number instead of a list and tasks without a type (the
/// old form of the field) do not hold the turn: what those tasks are is not known.
fn held_tasks(payload: &Map<String, Value>) -> Vec<String> {
    let Some(Value::Array(tasks)) = payload.get("background_tasks") else {
        return Vec::new();
    };
    tasks
        .iter()
        .filter_map(Value::as_object)
        .filter(|task| {
            task.get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind != "subagent")
        })
        .map(|task| {
            let described = text_of(task, &["description"]);
            if described.is_empty() {
                text_of(task, &["command", "name", "type"])
            } else {
                described
            }
        })
        .collect()
}

/// The text of the first field that is set; an empty string if none is.
fn text_of(payload: &Map<String, Value>, keys: &[&str]) -> String {
    pick(payload, keys).map(value_text).unwrap_or_default()
}

/// Keeps only the characters of an identifier that are safe in a file name.
pub(crate) fn sanitize(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        .take(80)
        .collect()
}

/// Handles one hook event: reads it from stdin and updates the state of the session.
/// Never fails and never lets a panic out.
pub fn run(agent: &str, event_arg: &str) {
    panic::set_hook(Box::new(|_| {}));
    let store = Store::new(Paths::from_env());
    let _ = store.ensure_dirs();
    let mut raw = Vec::new();
    let _ = io::stdin().lock().read_to_end(&mut raw);

    let handled = panic::catch_unwind(AssertUnwindSafe(|| handle(&store, agent, event_arg, &raw)));
    match handled {
        Ok(Ok(())) => log(&store, None),
        Ok(Err(err)) => log(&store, Some(&err.to_string())),
        Err(_) => log(
            &store,
            Some(t!(
                "internal error while handling the event",
                "внутренняя ошибка при обработке события",
                "внутрішня помилка під час обробки події"
            )),
        ),
    }
    if agent == "gemini" {
        let _ = io::stdout().write_all(b"{}\n");
    }
}

/// The main work of the hook. Errors go back to the caller and end up in `hook.log`.
fn handle(store: &Store, agent_arg: &str, event_arg: &str, raw: &[u8]) -> Result<()> {
    let settings = Settings::load(&store.paths.conf_file);
    let agent = match sanitize(agent_arg) {
        name if name.is_empty() => "unknown".to_string(),
        name => name,
    };
    let parsed: Option<Value> = serde_json::from_slice(raw).ok();
    if settings.get("DISP_DEBUG") == Some("1") {
        dump_payload(store, &agent, parsed.as_ref());
    }
    let empty = Map::new();
    let raw_payload = parsed.as_ref().and_then(Value::as_object).unwrap_or(&empty);

    // Antigravity CLI names its events and fields its own way: they are translated into
    // the shape of the other agents first.
    let translated;
    let mut agy_event = None;
    let (event, payload) = if agent == antigravity::AGENT {
        let Some(agy) = antigravity::translate(raw_payload) else {
            return Ok(());
        };
        translated = agy.payload.clone();
        let name = agy.name.clone();
        agy_event = Some(agy);
        (name, &translated)
    } else {
        let event = match text_of(raw_payload, &["hook_event_name"]) {
            name if name.is_empty() => event_arg.to_string(),
            name => name,
        };
        (event, raw_payload)
    };
    let Some(action) = Action::from_event(&event) else {
        return Ok(());
    };
    // A spare process of Claude Code reports the start of a session before it has got any
    // work, and it may never get any. The row of such a session appears with its first real
    // event.
    if agent == "claude" && action == Action::Start && detect::under_claude_spare() {
        return Ok(());
    }

    let sid = match sanitize(&text_of(
        payload,
        &["session_id", "sessionId", "thread_id", "conversation_id"],
    )) {
        id if id.is_empty() => format!("nosid-{}", parent_id()),
        id => id,
    };
    let cwd = match text_of(payload, &["cwd"]) {
        dir if dir.is_empty() => std::env::current_dir()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default(),
        dir => dir,
    };

    let file = store.session_file(&agent, &sid);
    // The previous state is read without the lock: the write is atomic, and here it is
    // needed only to decide what is worth looking up anew.
    let before = store::read_session(&file);
    let transcript = text_of(payload, &["transcript_path"]);

    // The task is taken from the directory the agent was started in, not from the current
    // one: otherwise it would change every time the agent moves to another directory. The
    // session remembers the launch directory; for a session that has none yet, it is looked
    // up on any event.
    let stored_root = before
        .as_ref()
        .and_then(|session| session.root.clone())
        .filter(|root| !root.is_empty());
    let boundary = stored_root.is_none() || matches!(action, Action::Start | Action::Prompt);
    let root = stored_root.unwrap_or_else(|| detect::launch_dir(&agent, &transcript, &cwd));

    // The agent may have been started in a common directory while it works in one of its
    // subdirectories: then the task is that subdirectory. The file the agent has just written
    // gives it away; until anything was written, the current directory will do as well if it
    // is inside the launch directory.
    let stored_project = before.as_ref().and_then(|session| session.project.clone());
    let written = if action == Action::Tool {
        detect::written_path(payload, &cwd)
    } else {
        None
    };
    let project = match (&written, &stored_project) {
        (Some(file), known) => detect::project_dir(&root, file, false, known.as_deref()),
        (None, None) if cwd != root => detect::project_dir(&root, Path::new(&cwd), true, None),
        _ => None,
    }
    .filter(|found| Some(found) != stored_project.as_ref());

    let fresh = boundary || project.is_some();
    let (task, branch) = if fresh {
        let base = project
            .as_ref()
            .or(stored_project.as_ref())
            .unwrap_or(&root);
        let (task, branch) = detect::project(base);
        (config::env_nonempty("DISP_TASK").unwrap_or(task), branch)
    } else {
        (String::new(), String::new())
    };

    // Where the session runs. An app with a window of its own (Claude Desktop, the ChatGPT
    // app, an editor extension, the Antigravity app) comes first: the session has no
    // terminal pane, whatever pane the app was started from. Codex 0.169 runs hooks in its
    // shared background process, whose environment is that of the pane it once started
    // from, so the place of a Codex session is looked up by its interface process: at turn
    // boundaries and while it is unknown. Hooks of a session in VS Code run in the
    // extension's server.
    let codex_host = if agent == "codex" {
        detect::codex_host()
    } else {
        detect::CodexHost::Agent
    };
    let agy_child = agy_event.as_ref().is_some_and(|agy| agy.child);
    let app = match agent.as_str() {
        antigravity::AGENT => agy_event.as_ref().and_then(|agy| agy.app),
        _ => detect::app_place(&agent),
    };
    let stored_place = before
        .as_ref()
        .map(|session| session.place.clone())
        .filter(|known| !known.is_empty() && known != "?");
    let place = match (app, codex_host) {
        (Some(app), _) => app.to_string(),
        (None, detect::CodexHost::Editor) => "vscode".to_string(),
        (None, detect::CodexHost::Daemon) => match stored_place {
            Some(known) if !boundary => known,
            stored => {
                detect::codex_place(&cwd, stored.as_deref()).unwrap_or_else(|| "?".to_string())
            }
        },
        // A subagent of agy keeps the place its session already has: the session is
        // where its root conversation runs.
        (None, detect::CodexHost::Agent) => match stored_place {
            Some(known) if agy_child => known,
            _ => detect::place(),
        },
    };

    // The title from the agent is looked up before the lock: asking zellij is slow. Tool
    // events are the most frequent, so on them it is looked up only while the title is not
    // found yet and not set by hand.
    let dir = detect::base_name(&cwd);
    let agent_title = if action == Action::Tool {
        let known = before
            .as_ref()
            .is_some_and(|session| matches!(session.tsrc.as_deref(), Some("agent" | "name")));
        if known {
            None
        } else {
            detect::agent_title(&agent, &sid, &transcript, false, &dir, &place, &settings)
        }
    } else {
        detect::agent_title(&agent, &sid, &transcript, true, &dir, &place, &settings)
    };

    // The process of the agent is remembered so that, if the session goes silent, it can be
    // checked later whether the process is alive.
    let process = match agent.as_str() {
        "claude" => procs::claude_process(&sid),
        antigravity::AGENT => procs::agy_process(),
        _ => None,
    };
    // The end of a turn of Claude Code: whether it waits for its background agents.
    let waiting_agents = if agent == "claude" && action == Action::Stop {
        let stale = settings.int("DISP_STALE_MIN", 30) * 60;
        agents::waiting_for(&transcript, config::now(), stale)
    } else {
        0
    };
    // Taken once, so that the seconds and the milliseconds of the event agree.
    let now_ms = config::now_ms();
    let ctx = Context {
        agent,
        sid,
        cwd,
        root,
        project,
        task,
        branch,
        fresh,
        place,
        now: now_ms.div_euclid(1000),
        now_ms: Some(now_ms),
        notify_min_sec: settings.int("DISP_NOTIFY_MIN_SEC", 120),
        auto_ok_on_exit: settings.get("DISP_AUTO_OK_ON_EXIT") == Some("1"),
        agent_title,
        process,
        transcript,
        waiting_agents,
    };

    let lock = store.lock()?;
    let old = store::read_session(&file);
    let mut outcome = step(old.as_ref(), payload, action, &ctx);
    if let Some(agy) = &agy_event {
        antigravity::note_agents(&mut outcome.state, agy, ctx.now);
    }
    store::write_session(&file, &outcome.state)?;
    if let Some(event) = &outcome.event {
        store.append_event(event)?;
    }
    drop(lock);

    if let Some(note) = &outcome.note {
        notify::send(note, &settings);
    }
    if panes::enabled(&settings) {
        label_pane(action, old.as_ref(), &outcome.state);
    }
    Ok(())
}

/// Keeps the label of the pane in line with the session: sets it at the boundaries of a
/// turn and when the title changed, and removes it when the session closes. On other events
/// zellij is not called: they are too frequent.
fn label_pane(action: Action, old: Option<&Session>, state: &Session) {
    if action == Action::End {
        panes::clear(&state.place, false);
        return;
    }
    let Some((_, pane)) = panes::target(&state.place) else {
        return;
    };
    let boundary = matches!(
        action,
        Action::Start | Action::Prompt | Action::Stop | Action::Fail | Action::Interrupt
    );
    let changed = old.map(|old| panes::label(pane, old)) != Some(panes::label(pane, state));
    if boundary || changed {
        panes::apply(state, false);
    }
}

/// Appends the raw event to `payloads.tsv` (the `DISP_DEBUG=1` mode).
fn dump_payload(store: &Store, agent: &str, payload: Option<&Value>) {
    let body = payload.map_or_else(|| "\"<not JSON>\"".to_string(), Value::to_string);
    let line = format!("{}\t{agent}\t{body}\n", Local::now().format("%F %T"));
    append(&store.paths.payloads(), &line);
}

/// Appends a message to `hook.log`. Without a message, only creates the file: it shows
/// that the hook was called.
fn log(store: &Store, message: Option<&str>) {
    let line = message
        .map(|text| format!("{} disp: {text}\n", Local::now().format("%F %T")))
        .unwrap_or_default();
    append(&store.paths.hook_log(), &line);
}

/// Appends text to a file with mode 600, ignoring errors.
fn append(path: &Path, text: &str) {
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
    {
        let _ = file.write_all(text.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::View;
    use serde_json::json;

    fn ctx(now: i64) -> Context {
        Context {
            agent: "claude".to_string(),
            sid: "s1".to_string(),
            cwd: "/work/nbx-142".to_string(),
            task: "nbx-142".to_string(),
            fresh: true,
            place: "zellij:main#3".to_string(),
            now,
            notify_min_sec: 120,
            ..Context::default()
        }
    }

    fn apply(old: Option<&Session>, event: &str, payload: Value, ctx: &Context) -> Outcome {
        let empty = Map::new();
        let action = Action::from_event(event).unwrap_or(Action::Start);
        step(old, payload.as_object().unwrap_or(&empty), action, ctx)
    }

    #[test]
    fn launch_directory_is_remembered_once() {
        let mut first = ctx(1000);
        first.root = "/work/nbx-142".to_string();
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "собери"}),
            &first,
        );
        assert_eq!(started.state.root.as_deref(), Some("/work/nbx-142"));

        // The agent went to a temporary directory: the current directory changes, but not the
        // launch directory and not the task.
        let mut later = ctx(1010);
        later.cwd = "/tmp/scratchpad".to_string();
        later.root = "/tmp/scratchpad".to_string();
        later.task = String::new();
        later.fresh = false;
        let moved = apply(Some(&started.state), "PostToolUse", json!({}), &later);
        assert_eq!(moved.state.cwd, "/tmp/scratchpad");
        assert_eq!(moved.state.root.as_deref(), Some("/work/nbx-142"));
        assert_eq!(moved.state.task, "nbx-142");
    }

    #[test]
    fn long_turn_notifies_with_duration_and_background_count() {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "Собери билд\nпод macOS"}),
            &ctx(1000),
        );
        assert_eq!(started.state.status, Status::Working);
        assert_eq!(started.state.title, "Собери билд под macOS");
        assert_eq!(
            started.event.map(|event| (event.from, event.to)),
            Some(("new".into(), "working".into()))
        );

        let stopped = apply(
            Some(&started.state),
            "Stop",
            json!({"last_assistant_message": "Билд готов", "background_tasks": [{"id": "b1"}]}),
            &ctx(1900),
        );
        assert_eq!(stopped.state.status, Status::Done);
        assert_eq!(stopped.state.bg, 1);
        assert_eq!(
            stopped.note.map(|note| note.text).as_deref(),
            Some("✅ nbx-142 · Claude закончил ход (15м) · в фоне: 1 · zellij:main#3")
        );
    }

    #[test]
    fn short_turn_stays_quiet() {
        let started = apply(None, "UserPromptSubmit", json!({"prompt": "x"}), &ctx(1000));
        let stopped = apply(Some(&started.state), "Stop", json!({}), &ctx(1030));
        assert!(stopped.note.is_none());
        assert_eq!(stopped.state.status, Status::Done);
    }

    #[test]
    fn permission_request_notifies_once() {
        let started = apply(None, "UserPromptSubmit", json!({"prompt": "x"}), &ctx(1000));
        let asked = apply(
            Some(&started.state),
            "PermissionRequest",
            json!({"tool_name": "Bash"}),
            &ctx(1100),
        );
        assert_eq!(asked.state.detail, "разрешение: Bash");
        assert!(asked.note.is_some());
        let again = apply(
            Some(&asked.state),
            "Notification",
            json!({"notification_type": "permission_prompt", "message": "Claude needs your permission"}),
            &ctx(1101),
        );
        assert!(again.note.is_none());
        assert_eq!(again.state.detail, "разрешение: Bash");
        assert!(again.event.is_none());
    }

    /// Codex passes the parent session in `session_id` and the child thread in `agent_id`.
    fn codex(now: i64) -> Context {
        Context {
            agent: "codex".to_string(),
            ..ctx(now)
        }
    }

    #[test]
    fn agy_event_without_its_process_drops_the_recorded_one() {
        let gone = Some(crate::model::AgentProcess { pid: 5, start: 7 });
        let session = |agent: &str| Session {
            agent: agent.to_string(),
            status: Status::Working,
            process: gone,
            ..Session::default()
        };
        let agy = Context {
            agent: antigravity::AGENT.to_string(),
            ..ctx(100)
        };
        let tool = |old: &Session, ctx: &Context| {
            step(Some(old), &Map::new(), Action::Tool, ctx)
                .state
                .process
        };
        assert_eq!(tool(&session(antigravity::AGENT), &agy), None);
        let claude = Context {
            agent: "claude".to_string(),
            ..ctx(100)
        };
        assert_eq!(tool(&session("claude"), &claude), gone);
    }

    fn newton() -> Value {
        json!({"tool_name": "exec_command", "agent_id": "child-1", "agent_type": "default"})
    }

    #[test]
    fn a_question_on_the_screen_is_news_once_per_question() {
        let ctx = Context {
            agent: antigravity::AGENT.to_string(),
            sid: "s".to_string(),
            place: "zellij:main#7".to_string(),
            now: 200,
            ..Context::default()
        };
        let working = Session {
            status: Status::Working,
            awaiting: Some(110),
            held: 1,
            ..Session::default()
        };
        let ask_about = |old: &Session, question: &str, key: &str| {
            let mut payload = Map::new();
            payload.insert("question".to_string(), question.into());
            payload.insert("key".to_string(), key.into());
            step(Some(old), &payload, Action::Asked, &ctx)
        };
        let ask = |old: &Session, question: &str| ask_about(old, question, question);
        let asked = ask(&working, "Create this file?");
        assert_eq!(asked.state.status, Status::Waiting);
        assert!(asked.note.is_some());
        assert_eq!(asked.state.rev, working.rev + 1);
        let again = ask(&asked.state, "Create this file?");
        assert!(again.note.is_none());
        // The same question still open keeps its number; another one gets the next.
        assert_eq!(again.state.question_no, asked.state.question_no);
        assert_eq!(asked.state.question_no, working.question_no + 1);
        let other = ask(&again.state, "Overwrite the file?");
        assert!(
            other
                .note
                .is_some_and(|note| note.text.contains("Overwrite the file?"))
        );
        // The same words about another file: news again, and the key follows.
        let same_words = ask_about(&other.state, "Overwrite the file?", "another file");
        assert!(same_words.note.is_some());
        assert_eq!(same_words.state.question_key, "another file");
        let answered = step(Some(&same_words.state), &Map::new(), Action::Answered, &ctx);
        assert_eq!(
            (
                answered.state.status,
                answered.state.awaiting,
                answered.state.held,
                answered.state.asks.is_empty(),
                answered.state.question_key.is_empty()
            ),
            (Status::Working, Some(110), 1, true, true)
        );
        // Asked again after it was answered: the same words and key, a new number.
        let anew = ask_about(&answered.state, "Overwrite the file?", "another file");
        assert!(anew.note.is_some());
        assert_eq!(anew.state.question_key, same_words.state.question_key);
        assert_eq!(anew.state.question_no, same_words.state.question_no + 1);
    }

    #[test]
    fn a_look_that_missed_the_question_counts_while_it_stays_open() {
        let ctx = Context {
            agent: antigravity::AGENT.to_string(),
            sid: "s".to_string(),
            place: "zellij:main#7".to_string(),
            now: 300,
            ..Context::default()
        };
        let mut payload = Map::new();
        payload.insert("question".to_string(), "Run the tests?".into());
        payload.insert("key".to_string(), "k1".into());
        let working = Session {
            status: Status::Working,
            ..Session::default()
        };
        let mut missed = step(Some(&working), &payload, Action::Asked, &ctx).state;
        missed.unseen = Some(290);
        // A tool of a child agent leaves the session's own question open: the look that
        // missed it still counts.
        let child = step(
            Some(&missed),
            &json!({"agent_id": "child-1"})
                .as_object()
                .cloned()
                .unwrap_or_default(),
            Action::Tool,
            &ctx,
        );
        assert_eq!(
            (child.state.status, child.state.unseen),
            (Status::Waiting, Some(290))
        );
        // A look that saw the question, and the session's own tool, start anew.
        let seen = step(Some(&child.state), &payload, Action::Asked, &ctx);
        assert_eq!(seen.state.unseen, None);
        let own = step(Some(&child.state), &Map::new(), Action::Tool, &ctx);
        assert_eq!((own.state.unseen, own.state.asks.is_empty()), (None, true));
    }

    #[test]
    fn the_own_turn_of_a_codex_session_is_kept() {
        let in_rollout = |now: i64, rollout: &str| Context {
            transcript: rollout.to_string(),
            ..codex(now)
        };
        let prompt = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x", "turn_id": "t1"}),
            &in_rollout(1000, "/r/parent.jsonl"),
        );
        assert_eq!(prompt.state.turn_id, "t1");
        // A child agent is in a turn of its own thread, written to a rollout of its own.
        let child = apply(
            Some(&prompt.state),
            "PostToolUse",
            json!({"agent_id": "child-1", "turn_id": "c9"}),
            &in_rollout(1010, "/r/child.jsonl"),
        );
        assert_eq!(child.state.turn_id, "t1");
        assert_eq!(child.state.transcript.as_deref(), Some("/r/parent.jsonl"));
        let own = apply(
            Some(&child.state),
            "PostToolUse",
            json!({"turn_id": "t2"}),
            &codex(1020),
        );
        assert_eq!(own.state.turn_id, "t2");
        // A prompt without a turn starts one whose name is not known.
        let next = apply(
            Some(&own.state),
            "UserPromptSubmit",
            json!({"prompt": "y"}),
            &codex(1030),
        );
        assert!(next.state.turn_id.is_empty());
    }

    #[test]
    fn the_turn_of_a_request_is_kept_while_it_is_open() {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x"}),
            &codex(1000),
        );
        let ask = |turn: &str| json!({"tool_name": "exec_command", "agent_id": "child-1", "agent_type": "default", "turn_id": turn});
        let asked = apply(
            Some(&started.state),
            "PermissionRequest",
            ask("turn-a"),
            &codex(1100),
        );
        assert_eq!(
            asked.state.ask_turns.get("child-1").map(String::as_str),
            Some("turn-a")
        );
        // The same thread asks again in its next turn: the request is of that turn now.
        let again = apply(
            Some(&asked.state),
            "PermissionRequest",
            ask("turn-b"),
            &codex(1200),
        );
        assert_eq!(
            again.state.ask_turns.get("child-1").map(String::as_str),
            Some("turn-b")
        );
        // A request without a turn keeps none, and a closed request takes its turn along.
        let bare = json!({"tool_name": "exec_command", "agent_id": "child-1"});
        let unknown = apply(
            Some(&again.state),
            "PermissionRequest",
            bare.clone(),
            &codex(1300),
        );
        assert!(unknown.state.ask_turns.is_empty());
        let asked = apply(
            Some(&unknown.state),
            "PermissionRequest",
            ask("turn-c"),
            &codex(1400),
        );
        let answered = apply(Some(&asked.state), "PostToolUse", bare, &codex(1410));
        assert!(answered.state.asks.is_empty());
        assert!(answered.state.ask_turns.is_empty());
    }

    #[test]
    fn the_moment_of_the_own_request_is_kept_while_it_is_open() {
        let at = |now: i64, ms: i64| Context {
            now_ms: Some(ms),
            ..codex(now)
        };
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x"}),
            &at(1000, 1_000_100),
        );
        assert_eq!(started.state.asked_ms, None);
        let asked = apply(
            Some(&started.state),
            "PermissionRequest",
            json!({"tool_name": "Bash"}),
            &at(1010, 1_010_400),
        );
        assert_eq!(asked.state.asked_ms, Some(1_010_400));
        // A child agent that asks or works meanwhile leaves the moment as it is.
        let child = apply(
            Some(&asked.state),
            "PermissionRequest",
            json!({"tool_name": "Bash", "agent_id": "child-1"}),
            &at(1012, 1_012_000),
        );
        let child = apply(
            Some(&child.state),
            "PostToolUse",
            json!({"tool_name": "Bash", "agent_id": "child-1"}),
            &at(1013, 1_013_000),
        );
        assert_eq!(child.state.asked_ms, Some(1_010_400));
        // A step without milliseconds counts in whole seconds.
        let again = apply(
            Some(&child.state),
            "PermissionRequest",
            json!({"tool_name": "Bash"}),
            &codex(1020),
        );
        assert_eq!(again.state.asked_ms, Some(1_020_000));
        // The request answered, the moment goes with it.
        let answered = apply(
            Some(&again.state),
            "PostToolUse",
            json!({"tool_name": "Bash"}),
            &at(1030, 1_030_000),
        );
        assert_eq!(
            (answered.state.asks.is_empty(), answered.state.asked_ms),
            (true, None)
        );
    }

    #[test]
    fn the_command_of_the_own_bash_request_is_kept_by_its_digest() {
        let bash = |command: &str| json!({"tool_name": "Bash", "tool_input": {"command": command}});
        let started = apply(None, "UserPromptSubmit", json!({"prompt": "x"}), &ctx(1000));
        let asked = apply(
            Some(&started.state),
            "PermissionRequest",
            bash("make check"),
            &ctx(1010),
        );
        let make = crate::procs::command_digest("make check");
        assert_eq!(asked.state.asked_command.as_deref(), Some(make.as_str()));
        // A child agent asks to run another command: the request of the session is kept.
        let mut child = bash("rm -r build");
        child["agent_id"] = json!("sub-1");
        let child = apply(Some(&asked.state), "PermissionRequest", child, &ctx(1012));
        assert_eq!(child.state.asked_command.as_deref(), Some(make.as_str()));
        // A request for another tool runs no command of its own, even one that names a
        // command in its input (an MCP tool).
        let edit = json!({"tool_name": "Edit", "tool_input": {"file_path": "/w/a"}});
        let edited = apply(Some(&asked.state), "PermissionRequest", edit, &ctx(1020));
        assert_eq!(edited.state.asked_command, None);
        let mcp = json!({"tool_name": "mcp__x__run", "tool_input": {"command": "make check"}});
        let mcp = apply(Some(&asked.state), "PermissionRequest", mcp, &ctx(1020));
        assert_eq!(mcp.state.asked_command, None);
        // The request answered, the command goes with it.
        let answered = apply(
            Some(&asked.state),
            "PostToolUse",
            json!({"tool_name": "Bash"}),
            &ctx(1030),
        );
        assert_eq!(answered.state.asked_command, None);
    }

    #[test]
    fn child_agent_keeps_the_session_waiting_while_the_parent_works_and_ends() {
        let mut started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x"}),
            &codex(1000),
        );
        started.state.agents = vec![crate::model::SubAgent {
            id: "child-1".into(),
            kind: "Newton".into(),
            what: "nested_qa".into(),
            running: true,
            ..Default::default()
        }];
        let asked = apply(
            Some(&started.state),
            "PermissionRequest",
            newton(),
            &codex(1100),
        );
        assert_eq!(asked.state.status, Status::Waiting);
        assert_eq!(asked.state.detail, "разрешение для Newton: exec_command");
        assert!(asked.note.is_some_and(|note| note.text.contains("Newton")));

        // The parent goes on with its own tools: the child still waits.
        let parent = json!({"tool_name": "exec_command"});
        let busy = apply(Some(&asked.state), "PostToolUse", parent, &codex(1102));
        assert_eq!(busy.state.status, Status::Waiting);
        assert_eq!(busy.state.detail, "разрешение для Newton: exec_command");
        assert!(busy.event.is_none());

        // The parent ends its turn: still waiting, and no "finished" notification.
        let stop = json!({"last_assistant_message": "готово"});
        let ended = apply(Some(&busy.state), "Stop", stop, &codex(1300));
        assert_eq!(ended.state.status, Status::Waiting);
        assert_eq!(ended.state.done_at, Some(1300));
        assert!(ended.note.is_none());
        assert!(ended.event.is_none());

        // The child got its answer and ran the command: the turn of the session is over.
        let child = json!({"tool_name": "exec_command", "agent_id": "child-1"});
        let answered = apply(Some(&ended.state), "PostToolUse", child, &codex(1310));
        assert_eq!(answered.state.status, Status::Done);
        assert!(answered.state.asks.is_empty());
        assert!(answered.state.detail.is_empty());
        assert!(answered.note.is_none());
        assert_eq!(
            answered.event.map(|event| (event.from, event.to)),
            Some(("waiting".into(), "done".into()))
        );
    }

    /// A parent that asked nothing itself, a child agent with an open request, and the
    /// parent's turn ended at `stop`.
    fn ended_while_child_asks(start: i64, stop: i64) -> Session {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x"}),
            &codex(start),
        );
        let asked = apply(
            Some(&started.state),
            "PermissionRequest",
            newton(),
            &codex(start),
        );
        let ended = apply(Some(&asked.state), "Stop", json!({}), &codex(stop));
        assert_eq!(ended.state.status, Status::Waiting);
        assert!(ended.state.turn_over);
        ended.state
    }

    #[test]
    fn parent_that_goes_on_after_its_stop_is_working_when_the_child_is_answered() {
        let child = json!({"tool_name": "exec_command", "agent_id": "child-1"});
        // The parent runs its own tool after the Stop.
        let ended = ended_while_child_asks(1000, 1300);
        let own = json!({"tool_name": "exec_command"});
        let resumed = apply(Some(&ended), "PostToolUse", own, &codex(1400));
        assert_eq!(resumed.state.status, Status::Waiting);
        assert!(!resumed.state.turn_over);
        let answered = apply(
            Some(&resumed.state),
            "PostToolUse",
            child.clone(),
            &codex(1410),
        );
        assert_eq!(answered.state.status, Status::Working);

        // The agent continues the turn itself with a task notification.
        let system = json!({
            "prompt": "<task-notification>done</task-notification>",
            "origin": "system"
        });
        let resumed = apply(Some(&ended), "UserPromptSubmit", system, &codex(1400));
        assert_eq!(resumed.state.status, Status::Waiting);
        assert_eq!(resumed.state.turn_started, Some(1000));
        let answered = apply(Some(&resumed.state), "PostToolUse", child, &codex(1410));
        assert_eq!(answered.state.status, Status::Working);
    }

    #[test]
    fn order_within_one_second_does_not_depend_on_timestamps() {
        // The turn starts and ends in the same second: it is over.
        let ended = ended_while_child_asks(1000, 1000);
        let gone = json!({"agent_id": "child-1", "agent_type": "default"});
        let stopped = apply(Some(&ended), "SubagentStop", gone, &codex(1010));
        assert_eq!(stopped.state.status, Status::Done);
        assert!(!stopped.state.turn_over);

        // A turn ends, and the next one starts in the same second: it is not over.
        let first = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x"}),
            &codex(900),
        );
        let done = apply(Some(&first.state), "Stop", json!({}), &codex(1000));
        let next = apply(
            Some(&done.state),
            "UserPromptSubmit",
            json!({"prompt": "y"}),
            &codex(1000),
        );
        let asked = apply(
            Some(&next.state),
            "PermissionRequest",
            newton(),
            &codex(1000),
        );
        let child = json!({"tool_name": "exec_command", "agent_id": "child-1"});
        let answered = apply(Some(&asked.state), "PostToolUse", child, &codex(1000));
        assert_eq!(answered.state.status, Status::Working);
    }

    #[test]
    fn child_agent_answer_during_the_parent_turn_goes_back_to_working() {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x"}),
            &codex(1000),
        );
        let asked = apply(
            Some(&started.state),
            "PermissionRequest",
            newton(),
            &codex(1100),
        );
        // Neither the list of agents nor a role names it.
        assert_eq!(asked.state.detail, "разрешение для агента: exec_command");
        let child = json!({"tool_name": "exec_command", "agent_id": "child-1"});
        let answered = apply(Some(&asked.state), "PostToolUse", child, &codex(1110));
        assert_eq!(answered.state.status, Status::Working);
        assert!(answered.state.detail.is_empty());
    }

    #[test]
    fn every_thread_that_asked_must_go_on() {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x"}),
            &codex(1000),
        );
        let first = apply(
            Some(&started.state),
            "PermissionRequest",
            newton(),
            &codex(1100),
        );
        let other =
            json!({"tool_name": "apply_patch", "agent_id": "child-2", "agent_type": "explorer"});
        let both = apply(Some(&first.state), "PermissionRequest", other, &codex(1101));
        assert_eq!(both.state.detail, "разрешение для explorer: apply_patch");
        assert!(both.note.is_none(), "the session already waits");

        // The second child is done with its turn without running the tool.
        let gone = json!({"agent_id": "child-2", "agent_type": "explorer"});
        let one = apply(Some(&both.state), "SubagentStop", gone, &codex(1102));
        assert_eq!(one.state.status, Status::Waiting);
        assert_eq!(one.state.detail, "разрешение для агента: exec_command");

        let child = json!({"tool_name": "exec_command", "agent_id": "child-1"});
        let none = apply(Some(&one.state), "PostToolUse", child, &codex(1103));
        assert_eq!(none.state.status, Status::Working);
    }

    #[test]
    fn child_agent_that_ends_its_turn_stops_waiting() {
        let done = Session {
            status: Status::Done,
            session_id: "s1".into(),
            turn_started: Some(900),
            done_at: Some(950),
            ..Session::default()
        };
        // A child agent asks after the parent ended its turn.
        let asked = apply(Some(&done), "PermissionRequest", newton(), &codex(1000));
        assert_eq!(asked.state.status, Status::Waiting);
        let gone = json!({"agent_id": "child-1", "agent_type": "default"});
        let stopped = apply(Some(&asked.state), "SubagentStop", gone, &codex(1010));
        assert_eq!(stopped.state.status, Status::Done);
        assert_eq!(stopped.state.done_at, Some(950));
    }

    #[test]
    fn a_person_typing_closes_open_questions() {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x"}),
            &codex(1000),
        );
        let asked = apply(
            Some(&started.state),
            "PermissionRequest",
            newton(),
            &codex(1100),
        );
        // A request from the agent itself does not answer the child agent.
        let system = json!({"prompt": "<task-notification>done</task-notification>"});
        let resumed = apply(Some(&asked.state), "UserPromptSubmit", system, &ctx(1110));
        assert_eq!(resumed.state.status, Status::Waiting);
        assert_eq!(resumed.state.asks.len(), 1);
        let typed = apply(
            Some(&resumed.state),
            "UserPromptSubmit",
            json!({"prompt": "y"}),
            &codex(1120),
        );
        assert_eq!(typed.state.status, Status::Working);
        assert!(typed.state.asks.is_empty());
    }

    #[test]
    fn own_question_is_answered_by_own_tool() {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "x"}),
            &codex(1000),
        );
        let asked = apply(
            Some(&started.state),
            "PermissionRequest",
            json!({"tool_name": "exec_command"}),
            &codex(1100),
        );
        assert_eq!(asked.state.detail, "разрешение: exec_command");
        // A child agent's tool does not answer the session's own question.
        let child = json!({"tool_name": "exec_command", "agent_id": "child-1"});
        let still = apply(Some(&asked.state), "PostToolUse", child, &codex(1101));
        assert_eq!(still.state.status, Status::Waiting);
        let own = apply(
            Some(&still.state),
            "PostToolUse",
            json!({"tool_name": "exec_command"}),
            &codex(1102),
        );
        assert_eq!(own.state.status, Status::Working);
        assert!(own.state.asks.is_empty());
    }

    #[test]
    fn subagent_tool_does_not_revive_a_finished_turn() {
        let done = Session {
            status: Status::Done,
            session_id: "s1".into(),
            ..Session::default()
        };
        let by_subagent = apply(
            Some(&done),
            "PostToolUse",
            json!({"tool_name": "Read", "agent_id": "sub-1"}),
            &ctx(10),
        );
        assert_eq!(by_subagent.state.status, Status::Done);
        let by_agent = apply(
            Some(&done),
            "PostToolUse",
            json!({"tool_name": "Bash"}),
            &ctx(10),
        );
        assert_eq!(by_agent.state.status, Status::Working);
    }

    #[test]
    fn turn_waiting_for_background_agents_is_not_over() {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "собери"}),
            &ctx(1000),
        );
        let mut waiting = ctx(1300);
        waiting.waiting_agents = 2;
        let stop = json!({"last_assistant_message": "жду агентов"});
        let held = apply(Some(&started.state), "Stop", stop.clone(), &waiting);
        assert_eq!(held.state.status, Status::Working);
        assert_eq!(
            (held.state.done_at, held.state.awaiting),
            (None, Some(1300))
        );
        // A tool of a background agent does not end the wait, but a tool of Claude Code itself
        // does.
        let agent_tool = json!({"tool_name": "Read", "agent_id": "a1"});
        let still = apply(Some(&held.state), "PostToolUse", agent_tool, &ctx(1400));
        assert_eq!(still.state.awaiting, Some(1300));
        let own = apply(
            Some(&held.state),
            "PostToolUse",
            json!({"tool_name": "Read"}),
            &ctx(1400),
        );
        assert_eq!(own.state.awaiting, None);
        assert_eq!(held.state.last_reply.as_deref(), Some("жду агентов"));
        assert!(held.note.is_none(), "о конце хода сообщать рано");
        // The agents finished, and Claude Code went on with the turn and finished it by itself.
        let done = apply(Some(&held.state), "Stop", stop, &ctx(1600));
        assert_eq!(done.state.status, Status::Done);
        assert_eq!(done.state.awaiting, None);
        assert!(done.note.is_some_and(|note| note.text.contains("10м")));
    }

    #[test]
    fn turn_waiting_for_a_background_command_is_paused() {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "Прогони проверки и закоммить"}),
            &ctx(1000),
        );
        let tasks = json!([
            {"id": "b2v6", "type": "shell", "status": "running", "description": "Full checks for build 0.1.094", "command": "make test"},
            {"id": "a1", "type": "subagent", "status": "running", "description": "Survey wiki", "agent_type": "Explore"},
        ]);
        let held = apply(
            Some(&started.state),
            "Stop",
            json!({"last_assistant_message": "Идёт прогон, после него закоммичу", "background_tasks": tasks}),
            &ctx(1300),
        );
        assert_eq!(held.state.status, Status::Working);
        assert_eq!(
            (held.state.awaiting, held.state.held, held.state.bg),
            (Some(1300), 1, 2)
        );
        assert_eq!(held.state.detail, "Full checks for build 0.1.094");
        assert_eq!(held.state.view(1300 + 3600, 30), View::Background);
        assert!(held.note.is_none(), "о конце хода сообщать рано");

        // Claude Code waits for input for a minute and reminds of it: the turn still waits for
        // the command.
        let idle = apply(
            Some(&held.state),
            "Notification",
            json!({"notification_type": "idle_prompt", "message": "Claude is waiting for your input"}),
            &ctx(1360),
        );
        assert_eq!(
            (idle.state.status, idle.state.awaiting),
            (Status::Working, Some(1300))
        );
        assert!(idle.note.is_none());

        // The command has finished: Claude Code goes on with the turn by itself with a task
        // notification.
        let resumed = apply(
            Some(&idle.state),
            "UserPromptSubmit",
            json!({"prompt": "<task-notification>\n<task-id>b2v6</task-id>\n<status>completed</status>\n</task-notification>", "origin": "system"}),
            &ctx(1540),
        );
        assert_eq!(resumed.state.status, Status::Working);
        assert_eq!((resumed.state.awaiting, resumed.state.held), (None, 0));
        assert_eq!(resumed.state.turn_started, Some(1000), "ход продолжается");
        assert_eq!(
            resumed.state.last_prompt.as_deref(),
            Some("Прогони проверки и закоммить")
        );
        assert_eq!(resumed.state.title, "Прогони проверки и закоммить");
        // The second task has finished while Claude Code has not finished its answer yet: there
        // is no wait any more, but the turn is the same.
        let second = apply(
            Some(&resumed.state),
            "UserPromptSubmit",
            json!({"prompt": "<task-notification>\n<task-id>b3k9</task-id>\n</task-notification>", "origin": "system"}),
            &ctx(1570),
        );
        assert_eq!(
            second.state.turn_started,
            Some(1000),
            "и после второго уведомления"
        );

        let done = apply(
            Some(&second.state),
            "Stop",
            json!({"last_assistant_message": "Закоммитил", "background_tasks": []}),
            &ctx(1600),
        );
        assert_eq!(done.state.status, Status::Done);
        assert!(done.note.is_some_and(|note| note.text.contains("(10м)")));
    }

    #[test]
    fn a_new_request_while_paused_starts_a_new_turn() {
        let started = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "подними сервер"}),
            &ctx(1000),
        );
        let server =
            json!([{"id": "b1", "type": "shell", "status": "running", "command": "npm run dev"}]);
        let held = apply(
            Some(&started.state),
            "Stop",
            json!({"background_tasks": server}),
            &ctx(1100),
        );
        assert_eq!(
            (held.state.held, held.state.detail.as_str()),
            (1, "npm run dev")
        );
        let asked = apply(
            Some(&held.state),
            "UserPromptSubmit",
            json!({"prompt": "теперь поправь заголовок", "origin": "user"}),
            &ctx(1200),
        );
        assert_eq!((asked.state.awaiting, asked.state.held), (None, 0));
        assert_eq!(asked.state.turn_started, Some(1200));
        assert_eq!(
            asked.state.last_prompt.as_deref(),
            Some("теперь поправь заголовок")
        );
        // The result of an old background task came in the middle of a new turn: the turn is
        // the same.
        let late = apply(
            Some(&asked.state),
            "UserPromptSubmit",
            json!({"prompt": "<task-notification>\n<task-id>b0</task-id>\n</task-notification>"}),
            &ctx(1250),
        );
        assert_eq!(late.state.turn_started, Some(1200));
        assert_eq!(
            late.state.last_prompt.as_deref(),
            Some("теперь поправь заголовок")
        );
        // The turn is over, and then a notification came: this is a new turn already.
        let finished = apply(Some(&late.state), "Stop", json!({}), &ctx(1260));
        let woken = apply(
            Some(&finished.state),
            "UserPromptSubmit",
            json!({"prompt": "<task-notification>\n<task-id>b0</task-id>\n</task-notification>"}),
            &ctx(1290),
        );
        assert_eq!(
            (woken.state.status, woken.state.turn_started),
            (Status::Working, Some(1290))
        );

        // The old form of the field (a number of tasks, or tasks without a type) does not hold
        // the turn, nor does an agent without the files that show it holds the turn.
        for tasks in [
            json!(1),
            json!([{"id": "b1"}]),
            json!([{"id": "a1", "type": "subagent"}]),
        ] {
            let counted = apply(
                Some(&asked.state),
                "Stop",
                json!({"background_tasks": tasks}),
                &ctx(1300),
            );
            assert_eq!((counted.state.status, counted.state.bg), (Status::Done, 1));
        }
        // Without a wait, the idle reminder ends a working turn, as before.
        let idle = apply(
            Some(&asked.state),
            "Notification",
            json!({"notification_type": "idle_prompt"}),
            &ctx(1300),
        );
        assert_eq!(idle.state.status, Status::Done);
    }

    #[test]
    fn interrupt_keeps_the_row_until_accepted() {
        let started = apply(None, "UserPromptSubmit", json!({"prompt": "x"}), &ctx(1000));
        let interrupted = apply(Some(&started.state), "Interrupt", json!({}), &ctx(1400));
        assert_eq!(interrupted.state.status, Status::Done);
        assert_eq!(interrupted.state.detail, "ход прерван");
        assert!(!interrupted.state.accepted);
        assert!(interrupted.note.is_none());
    }

    #[test]
    fn manual_name_beats_agent_title() {
        let mut context = ctx(1000);
        context.agent_title = Some("Сборка и подпись macOS-билда".to_string());
        let titled = apply(
            None,
            "UserPromptSubmit",
            json!({"prompt": "ну давай"}),
            &context,
        );
        assert_eq!(titled.state.title, "Сборка и подпись macOS-билда");
        assert_eq!(titled.state.tsrc.as_deref(), Some("agent"));

        let named = Session {
            title: "жду билд из CI".into(),
            tsrc: Some("name".into()),
            ..titled.state
        };
        let after = apply(Some(&named), "Stop", json!({}), &context);
        assert_eq!(after.state.title, "жду билд из CI");
    }

    #[test]
    fn session_end_is_journaled_and_auto_accept_is_opt_in() {
        let done = Session {
            status: Status::Done,
            session_id: "s1".into(),
            ..Session::default()
        };
        let strict = apply(
            Some(&done),
            "SessionEnd",
            json!({"reason": "exit"}),
            &ctx(10),
        );
        assert!(strict.state.ended && !strict.state.accepted);
        assert_eq!(strict.event.map(|event| event.to).as_deref(), Some("ended"));

        let mut lenient = ctx(10);
        lenient.auto_ok_on_exit = true;
        let accepted = apply(
            Some(&done),
            "SessionEnd",
            json!({"reason": "prompt_input_exit"}),
            &lenient,
        );
        assert!(accepted.state.accepted);
    }

    #[test]
    fn session_id_cannot_escape_the_sessions_dir() {
        assert_eq!(sanitize("../../etc/x y"), "....etcxy");
        assert_eq!(sanitize(&"a".repeat(200)).len(), 80);
    }
}
