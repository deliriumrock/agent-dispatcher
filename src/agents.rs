//! The agents a session starts: Claude Code subagents and Codex child agents.
//!
//! Claude Code puts the directory `<session>/subagents/` next to the session transcript. It
//! holds, for each agent, `agent-<id>.meta.json` (the type, the description, whether it runs
//! in the background, and `"finished": true` once it ends) and the agent transcript
//! `agent-<id>.jsonl`. Codex writes the rollout of a child agent as the rollout of a separate
//! session with a link to the parent one (`observe::codex_children`).
//!
//! Every few seconds the sweep (`observe::sync`) updates the list of agents of the open
//! sessions: those that worked in the current turn and those still working. The hook at
//! the end of a Claude Code turn checks whether the turn waits for its background agents
//! (`waiting_for`) or other background tasks (`Session::held`): then the turn is not over.
//! When they finish, Claude Code goes on with the turn by itself; if it stays silent
//! instead, and its transcript ends with the end of an answer, the sweep ends the turn
//! (`finish`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::antigravity;
use crate::config::{self, Settings, env_nonempty};
use crate::detect::Unanswered;
use crate::hook::{self, Action, Context};
use crate::model::{Session, Status, SubAgent};
use crate::notify;
use crate::observe;
use crate::panes;
use crate::procs;
use crate::store::{self, Store};
use crate::tr;

/// How many finished agents of one session to remember: a code review can have a few dozen
/// of them. All working ones are remembered.
const KEEP: usize = 20;
/// How many seconds after the end of the last background agent to wait for Claude Code to
/// go on with the turn by itself, before the sweep ends the turn.
const GRACE_SEC: i64 = 60;
/// How many bytes from the end of an agent transcript to look through for its last record.
const LOG_TAIL: u64 = 64 * 1024;
/// The same for the transcript of the session itself: after the end of an answer Claude Code
/// appends service records of tens of kilobytes to it.
const TRANSCRIPT_TAIL: u64 = 512 * 1024;

/// Updates the lists of agents of the open sessions on this machine.
pub fn sweep(store: &Store) {
    let settings = Settings::load(&store.paths.conf_file);
    sweep_at(store, &settings, config::now(), &codex_home());
}

fn sweep_at(store: &Store, settings: &Settings, now: i64, codex_home: &Path) {
    let stale = settings.int("DISP_STALE_MIN", 30) * 60;
    close_exited_at(store, now);
    let all = store.all();
    let open: Vec<(PathBuf, Session)> = all
        .iter()
        .filter(|(_, session)| tracked(session))
        .cloned()
        .collect();
    // zellij is read before anything else, all at once: the panes of agy sessions, and
    // what the programs reported in the panes of sessions that wait for an answer or
    // may have been stopped with Escape.
    let looked: HashSet<String> = open
        .iter()
        .filter(|(_, session)| watched(session, &all))
        .map(|(_, session)| session.place.clone())
        .collect();
    let (screens, reports) = read_zellij(looked, reported(&open, &all));
    // The commands of Claude Code sessions that wait for an answer are looked for in
    // `/proc`, once for the sweep.
    let commands = open
        .iter()
        .any(|(_, session)| answerable_by_command(session))
        .then(procs::Procs::scan);
    let parents: HashMap<String, i64> = open
        .iter()
        .filter(|(_, session)| session.agent == "codex")
        .map(|(_, session)| (session.session_id.clone(), turn_start(session)))
        .collect();
    let mut codex = if parents.is_empty() {
        HashMap::new()
    } else {
        observe::codex_children(&codex_home.join("sessions"), &parents, now, stale)
    };
    let now_ms = now * 1000;
    for (file, session) in open {
        let report =
            panes::target(&session.place).and_then(|(zellij, pane)| reports.get(zellij)?.get(pane));
        if report
            .is_some_and(|report| stoppable(&session, &all) && stopped_by(&session, report, now_ms))
        {
            // By the records as they are under the lock, the session must still be the
            // one its pane shows: another may have come to the pane while it was read.
            end_turn(
                store,
                settings,
                &file,
                &session,
                &observe::TurnEnd::Aborted,
                now,
                &|old: &Session| stoppable(old, &store.all()),
            );
            continue;
        }
        if report.is_some_and(|report| answerable(&session, &all) && answered_by(&session, report))
        {
            take_answer(store, &file, &session, now, &|old: &Session| {
                answerable(old, &store.all())
            });
        } else if !report.is_some_and(|report| still_blocked(&session, report))
            && commands.as_ref().is_some_and(|procs| {
                answerable_by_command(&session) && answered_by_command(&session, procs)
            })
        {
            take_answer(store, &file, &session, now, &answerable_by_command);
        }
        if session.agent == "codex" {
            let over: Vec<(String, String)> = session
                .ask_turns
                .iter()
                .filter(|(thread, _)| !thread.is_empty() && session.asks.contains_key(*thread))
                .filter(|(thread, turn)| observe::codex_turn_ended(codex_home, thread, turn))
                .map(|(thread, turn)| (thread.clone(), turn.clone()))
                .collect();
            if !over.is_empty() {
                close_asks(store, &file, &over, now);
            }
            if let Some(end) = own_turn_end(&session, now) {
                end_turn(store, settings, &file, &session, &end, now, &|_| true);
            }
        }
        if session.agent == antigravity::AGENT {
            // A question on the pane is looked for first: a turn that asks is not silent.
            let read = screens
                .get(&session.place)
                .filter(|_| watched(&session, &all));
            let quiet = agy_asks(store, settings, &file, &session, read, now);
            if quiet && agy_held_too_long(&session, now, stale) {
                finish(store, settings, &file, &session, now, |old: &Session| {
                    agy_held_too_long(old, now, stale)
                });
            }
            continue;
        }
        let found = match session.agent.as_str() {
            "claude" => match session.transcript.as_deref() {
                Some(transcript) if !transcript.is_empty() => {
                    claude_found(Path::new(transcript), now, stale)
                }
                _ => continue,
            },
            "codex" => codex
                .remove(&session.session_id)
                .unwrap_or_default()
                .into_iter()
                .map(|agent| Found {
                    agent,
                    marked: false,
                })
                .collect(),
            _ => continue,
        };
        if held_too_long(&session, &found, now, stale) {
            finish(store, settings, &file, &session, now, |old: &Session| {
                claude_held_too_long(old, now, stale)
            });
        }
        let agents = keep(
            found.into_iter().map(|found| found.agent).collect(),
            turn_start(&session),
        );
        if agents == session.agents {
            continue;
        }
        // No right to write: try again on the next sweep.
        let Ok(_lock) = store.lock() else {
            return;
        };
        // Reread under the lock: a hook may have just updated the session.
        if let Some(mut fresh) = store::read_session(&file).filter(tracked) {
            fresh.agents = agents;
            // Could not write: try again on the next sweep.
            let _ = store::write_session(&file, &fresh);
        }
    }
}

/// Closes the open requests of Codex threads whose turn of the request is over by their
/// rollouts (`over`: the thread and the turn it asked in), as a `SubagentStop` of each
/// would close it. Codex reports the end of a child agent to no hook, and a turn aborted
/// while the agent asked runs no tool that would answer: without this the session would
/// wait for good, even with its own turn done.
///
/// Under the lock a request is closed only if it is still the one the sweep judged: the
/// same thread asking in the same turn. A request the thread made since, in its next
/// turn, stays. Without the lock nothing is written, and the next sweep tries again.
fn close_asks(store: &Store, file: &Path, over: &[(String, String)], now: i64) {
    let Some(_lock) = store.try_lock() else {
        return;
    };
    let Some(mut state) = store::read_session(file).filter(tracked) else {
        return;
    };
    let ctx = Context {
        agent: state.agent.clone(),
        sid: state.session_id.clone(),
        place: state.place.clone(),
        process: state.process,
        now,
        ..Context::default()
    };
    // The sweep does not learn whether Codex reported the end of the agent as well: the
    // count of running subagents stays as the hooks left it.
    let subagents = state.subagents;
    let mut events = Vec::new();
    let mut closed = false;
    for (thread, turn) in over {
        if state.ask_turns.get(thread) != Some(turn) || !state.asks.contains_key(thread) {
            continue;
        }
        closed = true;
        let mut payload = serde_json::Map::new();
        payload.insert("agent_id".to_string(), thread.clone().into());
        let outcome = hook::step(Some(&state), &payload, Action::SubagentDown, &ctx);
        state = outcome.state;
        events.extend(outcome.event);
    }
    if !closed {
        return;
    }
    state.subagents = subagents;
    if store::write_session(file, &state).is_err() {
        return;
    }
    for event in &events {
        let _ = store.append_event(event);
    }
}

/// How long a Codex session that works or waits must have said nothing before its
/// rollout is read for the end of its turn: a turn that ends well ends with a hook.
const TURN_END_QUIET_SEC: i64 = 5;

/// How the current turn of Codex session `session` ended, when Codex ended it with no
/// hook: with an error, such as a spent usage limit. Only a session that still works or
/// waits, knows its turn (`Session::turn_id`) and has said nothing for
/// `TURN_END_QUIET_SEC` is looked at, in its rollout (`Session::transcript`). A session
/// that waits for a child agent after the end of its own turn (`Session::turn_over`) is
/// not: the hook has ended that turn already, and the child's request closes by the
/// child's own turn (`close_asks`).
fn own_turn_end(session: &Session, now: i64) -> Option<observe::TurnEnd> {
    if !matches!(session.status, Status::Working | Status::Waiting)
        || session.turn_over
        || session.turn_id.is_empty()
        || now - session.updated < TURN_END_QUIET_SEC
    {
        return None;
    }
    let rollout = session.transcript.as_deref()?;
    observe::codex_turn_end(Path::new(rollout), &session.turn_id)
}

/// Ends the turn of session `seen` as it ended with no hook (`end`), with the status and
/// the notification that the hook would have given: a turn that failed with an error is
/// "failed", with what went wrong; one that completed is "done"; one that was aborted is
/// interrupted. The end is read from the rollout of Codex ([`own_turn_end`]), or from
/// the report of Claude Code or agy stopped with Escape ([`stopped_by`]). As in
/// [`finish`], the record must be untouched since the sweep saw it, still at work in the
/// same turn, and still one the end was read for (`still`, by the records as they are
/// under the lock); without the lock nothing is written. Escape stops the subagents of
/// agy with its turn, but not the background agents of Claude Code: they stay counted
/// (`Session::subagents`), and a request one of them made stays open
/// ([`keep_child_asks`]).
fn end_turn(
    store: &Store,
    settings: &Settings,
    file: &Path,
    seen: &Session,
    end: &observe::TurnEnd,
    now: i64,
    still: &dyn Fn(&Session) -> bool,
) {
    let Some(lock) = store.try_lock() else {
        return;
    };
    let Some(old) = store::read_session(file) else {
        return;
    };
    if !tracked(&old)
        || old.rev != seen.rev
        || old.updated != seen.updated
        || old.turn_id != seen.turn_id
        || !matches!(old.status, Status::Working | Status::Waiting)
        || !still(&old)
    {
        return;
    }
    // No hook is behind this end of the turn: the agent's process stays as recorded.
    let ctx = Context {
        agent: old.agent.clone(),
        sid: old.session_id.clone(),
        place: old.place.clone(),
        process: old.process,
        now,
        notify_min_sec: settings.int("DISP_NOTIFY_MIN_SEC", 120),
        ..Context::default()
    };
    let mut payload = serde_json::Map::new();
    let action = match end {
        observe::TurnEnd::Completed => Action::Stop,
        observe::TurnEnd::Aborted => Action::Interrupt,
        observe::TurnEnd::Failed {
            message,
            kind,
            reset,
        } => {
            let until = match reset {
                Some(observe::Reset::At(at)) if *at > now => {
                    Some(crate::text::local_time(*at, "%d.%m %H:%M"))
                }
                // A limit restored by now is spent again, until a time Codex did not count.
                Some(observe::Reset::At(_)) | None => None,
                Some(observe::Reset::Said(words)) => Some(words.clone()),
            };
            payload.insert(
                "error".to_string(),
                failure_text(message, kind, until.as_deref()).into(),
            );
            Action::Fail
        }
    };
    let mut outcome = hook::step(Some(&old), &payload, action, &ctx);
    if old.agent == antigravity::AGENT {
        // Escape stops the subagents of agy with its turn.
        antigravity::children_ended(&mut outcome.state);
    } else if old.agent == "claude" {
        // Escape stops the turn of Claude Code itself, and its background agents go on:
        // they stay counted, so a command one of them starts is not taken for the answer
        // to a request of the session (`answerable_by_command`).
        outcome.state.subagents = old.subagents;
        if keep_child_asks(&old, &mut outcome.state) {
            // The session waits on: the journal gets the status it is left in, and
            // nothing when that is the one it had.
            let status = outcome.state.status.as_str();
            outcome.event = outcome
                .event
                .take()
                .filter(|event| event.from != status)
                .map(|mut event| {
                    event.to = status.to_string();
                    event
                });
        }
    }
    if store::write_session(file, &outcome.state).is_err() {
        return;
    }
    if let Some(event) = &outcome.event {
        let _ = store.append_event(event);
    }
    drop(lock);
    if let Some(note) = &outcome.note {
        notify::send(note, settings);
    }
}

/// Keeps in `state`, the session `old` after its turn was stopped with Escape, the
/// requests of its child agents. Escape stops the turn of Claude Code itself, and its
/// background agents go on: a request one of them made, before the end was read or
/// after it, still needs an answer. The session then waits for it with its own turn
/// over (`Session::turn_over`), as after a `Stop` with a request open, and is done once
/// the child goes on. The request of the session itself is gone: Escape declines it.
/// Returns whether a request was kept.
fn keep_child_asks(old: &Session, state: &mut Session) -> bool {
    let asks: indexmap::IndexMap<String, String> = old
        .asks
        .iter()
        .filter(|(thread, _)| !thread.is_empty())
        .map(|(thread, asked)| (thread.clone(), asked.clone()))
        .collect();
    let Some(asked) = asks.values().last().cloned() else {
        return false;
    };
    state.asks = asks;
    state.status = Status::Waiting;
    state.detail = asked;
    state.turn_over = true;
    true
}

/// What a turn of Codex that failed shows: for a spent usage limit, until when it is
/// spent (`until`), if that is known; otherwise the message of Codex, or the kind of the
/// error when it has none.
fn failure_text(message: &str, kind: &str, until: Option<&str>) -> String {
    if kind == "usage_limit_exceeded" {
        let when = until.unwrap_or_default();
        return if when.is_empty() {
            tr!("usage limit spent", "лимит исчерпан", "ліміт вичерпано")
        } else {
            tr!(
                "usage limit spent until {when}",
                "лимит исчерпан до {when}",
                "ліміт вичерпано до {when}"
            )
        };
    }
    if message.is_empty() {
        kind.to_string()
    } else {
        message.to_string()
    }
}

/// An agent as its files show it, and whether Claude Code puts an end mark on it.
#[derive(Clone, Debug)]
struct Found {
    agent: SubAgent,
    marked: bool,
}

/// The turn waited for background work, the work has ended, and Claude Code has been silent
/// for `GRACE_SEC` already without going on with the turn by itself.
///
/// That the agents have ended is seen from their files. Other background tasks
/// (`Session::held`), such as commands, monitors and workflows, leave no marks: until Claude
/// Code goes on with the turn, they count as running. A turn that waits for them longer than
/// the silence threshold `stale` waits for something that will not end by itself, such as a
/// server started in the background: the turn is over.
///
/// For a long time there may be no hook that shows Claude Code went on with the turn: it
/// does not report the start of its tool, and reports the end only when, for example, the
/// tests finish. So the silence is also checked by the session transcript: it has not
/// changed for `GRACE_SEC`, and its last conversation record is the end of an answer, not a
/// tool call or a started answer.
fn held_too_long(session: &Session, found: &[Found], now: i64, stale: i64) -> bool {
    let Some(awaiting) = session.awaiting else {
        return false;
    };
    if session.status != Status::Working || found.iter().any(Found::holds) {
        return false;
    }
    if session.held > 0 && now - awaiting < stale {
        return false;
    }
    let Some(transcript) = session
        .transcript
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(Path::new)
    else {
        return false;
    };
    let quiet_since = found
        .iter()
        .filter(|found| found.agent.background)
        .map(|found| found.agent.updated)
        .chain(modified(transcript))
        .fold(session.updated, i64::max);
    now - quiet_since >= GRACE_SEC && answered(transcript, TRANSCRIPT_TAIL)
}

/// [`held_too_long`] for a Claude Code session as its files are now.
fn claude_held_too_long(session: &Session, now: i64, stale: i64) -> bool {
    let found = session
        .transcript
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(|transcript| claude_found(Path::new(transcript), now, stale))
        .unwrap_or_default();
    held_too_long(session, &found, now, stale)
}

/// Closes the sessions of Antigravity CLI whose `agy` process is gone.
///
/// agy reports no end of the session, so a session left after `agy` exits would stay
/// open, and `disp ok --ended` would skip it. The process the hook recorded tells:
/// once it is gone, the session ends as it would on `SessionEnd`. Accepted sessions are
/// closed too: their acceptance stays. The sweep runs this, and so does `disp ok`, which
/// selects by the closure.
pub fn close_exited(store: &Store) {
    close_exited_at(store, config::now());
}

/// Ends every session of agy whose process is gone, as `SessionEnd` would: the row says
/// "closed". The status stays: a finished turn is still done and waits for review, an
/// unfinished one shows as interrupted.
///
/// The store is read once without the lock to see whether anything has exited, and once
/// more under it, where the decision is taken on fresh records: a session resumed by a
/// new `agy` has recorded that process. Without the lock nothing is closed, the next
/// round tries again.
///
/// The pane label stays. The exit is noticed late, and by then the pane may belong to
/// another session or carry a title set by hand; zellij cannot take a name off only if
/// it is still the expected one, and the hooks of other sessions label panes without
/// waiting. The label goes when another session labels the pane, or with `disp unlabel`.
fn close_exited_at(store: &Store, now: i64) {
    if !store.all().iter().any(|(_, session)| exited(session)) {
        return;
    }
    let Some(_lock) = store.try_lock() else {
        return;
    };
    for (file, session) in store.all() {
        if !exited(&session) {
            continue;
        }
        let ctx = Context {
            agent: session.agent.clone(),
            sid: session.session_id.clone(),
            place: session.place.clone(),
            process: session.process,
            now,
            ..Context::default()
        };
        let mut payload = serde_json::Map::new();
        payload.insert("reason".to_string(), "process_gone".into());
        let mut outcome = hook::step(Some(&session), &payload, Action::End, &ctx);
        antigravity::children_ended(&mut outcome.state);
        if store::write_session(&file, &outcome.state).is_err() {
            continue;
        }
        if let Some(event) = &outcome.event {
            let _ = store.append_event(event);
        }
    }
}

/// A session of agy that is still open and whose recorded `agy` process is gone.
///
/// The process is looked at now, so this is the check to make right before a pane is
/// labelled for a session: its pane may have gone to another session since the record
/// was read.
pub fn exited(session: &Session) -> bool {
    session.agent == antigravity::AGENT
        && !session.ended
        && session.container.is_none()
        && session.process.is_some_and(procs::gone)
}

/// A held turn of agy that the session has been silent on for `stale` seconds.
///
/// A turn that waits for background work (`fullyIdle` false) is held while anything
/// shows that work goes on: an event of the session or of a subagent, a change of the
/// session's transcript or of the transcript of a subagent that has not ended. After
/// `stale` seconds without any of them the turn ends as done, as a Claude Code turn
/// held for a server does: a command that runs that long without a word is not told
/// apart from one that will never end.
fn agy_held_too_long(session: &Session, now: i64, stale: i64) -> bool {
    if session.awaiting.is_none() || session.status != Status::Working {
        return false;
    }
    let transcript = session.transcript.as_deref().unwrap_or_default();
    let children = session
        .agents
        .iter()
        .filter(|agent| agent.running)
        .filter_map(|agent| match &agent.transcript {
            Some(own) => Some(PathBuf::from(own)),
            None => antigravity::sibling_transcript(transcript, &session.session_id, &agent.id),
        });
    let quiet_since = Some(PathBuf::from(transcript))
        .filter(|path| !transcript.is_empty() && path.is_absolute())
        .into_iter()
        .chain(children)
        .filter_map(|path| modified(&path))
        .fold(session.updated, i64::max);
    now - quiet_since >= stale
}

/// How long a look at a pane waits for the lock of the state: what it saw can wait for
/// the next sweep, the sweep should not wait for it.
const LOOK_LOCK_WAIT: Duration = Duration::from_millis(200);

/// How long one sweep may spend reading panes. zellij can hang, and whatever commands
/// and panels run the sweep wait for it.
const READ_BUDGET: Duration = Duration::from_secs(2);

/// What a sweep read from zellij ([`read_zellij`]): the screens of panes by place, and
/// what the programs last reported of themselves by zellij session and pane number.
type ZellijReads = (
    HashMap<String, Result<String, Unanswered>>,
    HashMap<String, HashMap<String, panes::Report>>,
);

/// Reads the screens of the panes at `places`, and what the programs in the panes of the
/// zellij sessions `zellijs` last reported of themselves (`panes::reports_until`), all at
/// once, each by the same deadline `READ_BUDGET` away: a zellij that hangs costs the
/// sweep that time once, and whatever another zellij shows is read all the same. A
/// zellij whose reports were not read in time, or failed, is left out: its sessions
/// keep waiting until the next sweep.
fn read_zellij(places: HashSet<String>, zellijs: HashSet<String>) -> ZellijReads {
    if places.is_empty() && zellijs.is_empty() {
        return (HashMap::new(), HashMap::new());
    }
    let deadline = Instant::now() + READ_BUDGET;
    thread::scope(|scope| {
        let screens: Vec<_> = places
            .into_iter()
            .map(|place| {
                scope.spawn(move || {
                    let screen = panes::screen_until(&place, deadline);
                    (place, screen)
                })
            })
            .collect();
        let reports: Vec<_> = zellijs
            .into_iter()
            .map(|zellij| {
                scope.spawn(move || {
                    let reports = panes::reports_until(&zellij, deadline);
                    (zellij, reports)
                })
            })
            .collect();
        let screens = screens
            .into_iter()
            .filter_map(|read| read.join().ok())
            .collect();
        let reports = reports
            .into_iter()
            .filter_map(|read| read.join().ok())
            .filter_map(|(zellij, reports)| Some((zellij, reports.ok()?)))
            .collect();
        (screens, reports)
    })
}

/// The zellij sessions whose listing a sweep reads for what the programs in their panes
/// reported (`panes::reports_until`), one for each: those with a pane of a session that
/// waits for an answer to its request, whether the report tells the answer
/// ([`answerable`]) or the commands do ([`answerable_by_command`]), since a report of
/// `blocked` outweighs the commands ([`still_blocked`]); and those with a pane of a
/// session at work whose report tells a turn stopped with Escape ([`stoppable`]).
fn reported(open: &[(PathBuf, Session)], all: &[(PathBuf, Session)]) -> HashSet<String> {
    open.iter()
        .filter(|(_, session)| {
            answerable(session, all) || answerable_by_command(session) || stoppable(session, all)
        })
        .filter_map(|(_, session)| panes::target(&session.place))
        .map(|(zellij, _)| zellij.to_string())
        .collect()
}

/// The name that the program of `agent` gives itself in its reports
/// (`panes::Report::app`), for the agents whose reports tell an answered request. Both
/// report `blocked` while they show a request for permission or a question, and `working`
/// once that is answered and the turn goes on: Codex 0.177 (`desired_program_status` in
/// `codex-rs/tui/src/chatwidget/status_surfaces.rs`) and Claude Code 2.1, as seen live.
fn reporting_app(agent: &str) -> Option<&'static str> {
    match agent {
        "codex" => Some("codex"),
        "claude" => Some("claude-code"),
        _ => None,
    }
}

/// The name that the program of `agent` gives itself in its reports, for the agents
/// whose report of `idle` in the middle of a turn tells that you stopped the turn with
/// Escape: Claude Code 2.1 and Antigravity CLI 1.5, as seen live. Neither runs a hook
/// then, and the record would stay at work. Codex writes the end of an aborted turn to
/// its rollout ([`own_turn_end`]).
fn stopping_app(agent: &str) -> Option<&'static str> {
    match agent {
        "claude" => Some("claude-code"),
        antigravity::AGENT => Some("antigravity"),
        _ => None,
    }
}

/// How long, in milliseconds, a report of `idle` must have been the last one before the
/// sweep takes the turn for stopped ([`stopped_by`]): agy reports `idle` for half a
/// second as a turn begins, and `working` after it.
const IDLE_SETTLE_MS: i64 = 2_000;

/// Whether the sweep reads the report of the program in the pane of `session` for a turn
/// you stopped: a session of an agent whose reports tell it ([`stopping_app`]), at work
/// in a turn of its own (working, or waiting for you), in a zellij pane that shows it
/// ([`in_front`]). A session that waits only for a child agent after its own turn ended
/// (`Session::turn_over`) has no turn to stop: the report tells nothing of the child's
/// request.
fn stoppable(session: &Session, all: &[(PathBuf, Session)]) -> bool {
    stopping_app(&session.agent).is_some()
        && matches!(session.status, Status::Working | Status::Waiting)
        && !session.turn_over
        && !session.ended
        && panes::target(&session.place).is_some()
        && in_front(session, all)
}

/// Whether `report`, the last report of the program in the pane of the session `seen`
/// at work, shows that you stopped its turn with Escape: the agent itself reports
/// `idle`, received in a later second than the start of the turn
/// (`Session::turn_started`, or the last change of a record that has none), and has
/// kept it for `IDLE_SETTLE_MS` by `now_ms`. A turn that ends well reports `done`, and
/// one that waits for you `blocked`; Escape on a request stops the turn as well. An
/// `idle` from before the turn, such as the one an agent reports as it starts, does not
/// count, nor does the one agy reports as a turn begins: it comes in the second of its
/// hook, and `working` replaces it at once. Hooks within the turn, of a child agent or
/// late ones of the tool you stopped, do not move the bound. Escape within the second
/// the turn began in is missed: the record stays at work, as before.
fn stopped_by(seen: &Session, report: &panes::Report, now_ms: i64) -> bool {
    let began = seen.turn_started.unwrap_or(seen.updated);
    stopping_app(&seen.agent) == Some(report.app.as_str())
        && report.state == "idle"
        && report.at_ms >= (began + 1) * 1000
        && now_ms - report.at_ms >= IDLE_SETTLE_MS
}

/// Whether `session` waits for an answer to its own request alone, the one the sweep
/// looks for signs of an answer to. A request of a child agent closes by the child's own
/// turn (`close_asks`), and so does a session that waits for one after its own turn has
/// ended (`Session::turn_over`).
fn waits_for_own(session: &Session) -> bool {
    session.status == Status::Waiting
        && session.asks.len() == 1
        && session.asks.contains_key("")
        && !session.turn_over
}

/// Whether the sweep reads the report of the program in the pane of `session` for the
/// answer to its request: a session of an agent whose reports tell it
/// ([`reporting_app`]), waiting for an answer to its own request alone ([`waits_for_own`]),
/// in a zellij pane that shows it ([`in_front`]).
fn answerable(session: &Session, all: &[(PathBuf, Session)]) -> bool {
    reporting_app(&session.agent).is_some()
        && waits_for_own(session)
        && panes::target(&session.place).is_some()
        && in_front(session, all)
}

/// Whether the sweep looks at the commands of `session` for the answer to its request: a
/// Claude Code session waiting for an answer to its own request alone ([`waits_for_own`]),
/// wherever it runs, a request to run a Bash command (`Session::asked_command`) with its
/// moment known, and no subagent at work. A request for another tool starts no command,
/// and a subagent runs its commands in shells of the same session: those are not told
/// from the command you approved, should it be the same.
fn answerable_by_command(session: &Session) -> bool {
    session.agent == "claude"
        && waits_for_own(session)
        && session.asked_ms.is_some()
        && session.asked_command.is_some()
        && session.subagents == 0
        && !session.agents.iter().any(|agent| agent.running)
}

/// Whether the waiting Claude Code session `seen` has had its request answered, told by
/// its processes: the very Bash command it asked to run (`Session::asked_command`) started
/// after the moment of the request (`procs::Procs::claude_command_after`). Claude Code
/// starts the command you approved right after you approve it, and no hook comes until it
/// ends. Outside zellij this is the only sign of the answer, in VS Code too. Another
/// command of the session, of the same message say, is not the answer.
fn answered_by_command(seen: &Session, procs: &procs::Procs) -> bool {
    match (seen.asked_ms, &seen.asked_command) {
        (Some(asked), Some(command)) => {
            procs.claude_command_after(&seen.session_id, asked, command)
        }
        _ => false,
    }
}

/// Whether `report`, the last report of the program in the pane of the waiting session
/// `seen`, shows the agent of the session still blocked: then its commands are no sign
/// of the answer ([`answered_by_command`]). The last report is what the program shows
/// now, whenever it came: Claude Code may report `blocked` just before its hook records
/// the request, and reports `working` once you answer.
fn still_blocked(seen: &Session, report: &panes::Report) -> bool {
    reporting_app(&seen.agent) == Some(report.app.as_str()) && report.state == "blocked"
}

/// Whether `report`, the last report of the program in the pane of the waiting session
/// `seen`, shows the request answered: the agent itself reports that it works, received
/// after the moment of the request (`Session::asked_ms`), to the millisecond. Neither
/// Codex nor Claude Code runs a hook when a person answers its request: the next one,
/// PostToolUse, comes when the approved command ends, many minutes later for a long one.
/// While the request is open, the report is `blocked`. Codex writes a report only when
/// its state or detail changes, so the `working` of an answer given right away stays the
/// last report all through the command: it counts however soon it came, while a report
/// from before the request does not. Hooks of child agents meanwhile change the record,
/// not the moment of the request. A request recorded before that moment was kept has
/// none and waits for the next hook.
fn answered_by(seen: &Session, report: &panes::Report) -> bool {
    reporting_app(&seen.agent) == Some(report.app.as_str())
        && report.state == "working"
        && seen.asked_ms.is_some_and(|asked| report.at_ms > asked)
}

/// Takes the request of the waiting session `seen` as answered ([`answered_by`],
/// [`answered_by_command`]): the session works again (`Action::Answered`), with no
/// notification. The change is made under the lock, and only to the record the sign was
/// read for: the same revision and time, and still one the sign is looked for in
/// (`still`, by the records as they are under the lock: for a report, the session must
/// still be the only one its pane may show). When the lock is busy, the next
/// sweep looks again.
fn take_answer(
    store: &Store,
    file: &Path,
    seen: &Session,
    now: i64,
    still: &dyn Fn(&Session) -> bool,
) {
    let Some(lock) = store.try_lock_for(LOOK_LOCK_WAIT) else {
        return;
    };
    let Some(old) = store::read_session(file) else {
        return;
    };
    if !tracked(&old)
        || old.rev != seen.rev
        || old.updated != seen.updated
        || old.place != seen.place
        || !still(&old)
    {
        return;
    }
    // No hook is behind this change: the agent's process stays as recorded.
    let ctx = Context {
        agent: old.agent.clone(),
        sid: old.session_id.clone(),
        place: old.place.clone(),
        process: old.process,
        now,
        ..Context::default()
    };
    let outcome = hook::step(Some(&old), &serde_json::Map::new(), Action::Answered, &ctx);
    if store::write_session(file, &outcome.state).is_err() {
        return;
    }
    if let Some(event) = &outcome.event {
        let _ = store.append_event(event);
    }
    drop(lock);
}

/// Whether the sweep looks at the pane of `session` for a question: an agy session at
/// work (working or waiting) in a zellij pane that shows it now ([`in_front`]). A
/// session that is idle or done is not looked at: a menu then is one you opened.
fn watched(session: &Session, all: &[(PathBuf, Session)]) -> bool {
    session.agent == antigravity::AGENT
        && matches!(session.status, Status::Working | Status::Waiting)
        && panes::target(&session.place).is_some()
        && in_front(session, all)
}

/// Whether the pane of the agy session `session` shows that session now, so that a
/// question on it is the session's own.
///
/// A session whose recorded process is gone, stopped (Ctrl+Z) or in the background of
/// its terminal is not in front. Besides, the session must be the only open one in its
/// pane that may be in front: a process in the foreground of its own terminal is not
/// yet in front of the pane, since a terminal multiplexer inside the pane gives each of
/// its windows a terminal of its own. A pane with two such sessions is ambiguous, and
/// neither of them is taken to be asked.
pub fn in_front(session: &Session, all: &[(PathBuf, Session)]) -> bool {
    in_front_by(session, all, &|process| {
        procs::in_front(process).or_else(|| procs::gone(process).then_some(false))
    })
}

/// [`in_front`] with `front` telling whether a process is in the foreground of its
/// terminal: `Some(false)` also for a process that is gone, `None` when it cannot be
/// told.
fn in_front_by(
    session: &Session,
    all: &[(PathBuf, Session)],
    front: &dyn Fn(crate::model::AgentProcess) -> Option<bool>,
) -> bool {
    if session.process.and_then(front) == Some(false) {
        return false;
    }
    !all.iter().any(|(_, other)| {
        (other.agent != session.agent || other.session_id != session.session_id)
            && !other.ended
            && other.place == session.place
            && other.process.and_then(front) != Some(false)
    })
}

/// Applies what the sweep read on the pane of a working or waiting session of agy
/// (`read`; `None` when the pane is not [`watched`]). agy tells its hooks nothing of a
/// question it asks: a permission prompt, a choice between ways to go on. The screen is
/// the only sign of it (`antigravity::choice`). Returns whether the turn may be ended
/// for silence: not while a question is on the pane, and not when zellij did not answer
/// in time, since nothing was seen. A pane that zellij cannot show does not keep the
/// turn, or a turn outside a live zellij would never end.
///
/// - A working session whose pane shows a question waits for you (`Action::Asked`), with
///   the notification of a permission request. Another question in place of the one
///   shown replaces it, with a notification of its own, even in the same words
///   (`Session::question_key`).
/// - A waiting session whose pane shows no question got its answer and works again
///   (`Action::Answered`), but only on the second such look in a later second
///   (`Session::unseen`): one look could catch the pane while agy redraws it.
/// - A session that is idle or done is not looked at: a menu then is one you opened.
///   Nor is a session that its pane does not show now ([`in_front`]).
///
/// The change is made only under the lock, and only to the record the pane was read
/// for: still open and not accepted, with the same revision (`Session::rev`), and still
/// the only session the pane may show, by the records as they are under the lock. A
/// hook that came in meanwhile knows better than the screen. When the lock is busy, the
/// next sweep looks again.
fn agy_asks(
    store: &Store,
    settings: &Settings,
    file: &Path,
    seen: &Session,
    read: Option<&Result<String, Unanswered>>,
    now: i64,
) -> bool {
    let screen = match read {
        None | Some(Err(Unanswered::Failed)) => return true,
        Some(Err(Unanswered::Late)) => return false,
        Some(Ok(screen)) => screen,
    };
    let choice = antigravity::choice(screen);
    let quiet = choice.is_none();
    look(store, settings, file, seen, choice, now);
    quiet
}

/// Applies a look at the pane of the agy session `seen` (see [`agy_asks`]): `choice` is
/// the question on it, `None` without one.
fn look(
    store: &Store,
    settings: &Settings,
    file: &Path,
    seen: &Session,
    choice: Option<antigravity::Choice>,
    now: i64,
) {
    // A step of the session, or a new mark of a look without the question.
    let change = match (&choice, seen.status, seen.unseen) {
        (Some(_), Status::Working, _) => Ok(Action::Asked),
        (Some(choice), Status::Waiting, _)
            if choice.key != seen.question_key || choice.detail() != seen.detail =>
        {
            Ok(Action::Asked)
        }
        (Some(_), Status::Waiting, Some(_)) => Err(None),
        (None, Status::Waiting, None) => Err(Some(now)),
        (None, Status::Waiting, Some(first)) if now > first => Ok(Action::Answered),
        _ => return,
    };
    let Some(lock) = store.try_lock_for(LOOK_LOCK_WAIT) else {
        return;
    };
    let Some(old) = store::read_session(file) else {
        return;
    };
    if !tracked(&old)
        || old.rev != seen.rev
        || old.updated != seen.updated
        || old.status != seen.status
        || old.place != seen.place
        || old.detail != seen.detail
        || old.question_key != seen.question_key
        || old.unseen != seen.unseen
    {
        return;
    }
    // Another conversation may have come to the pane while it was read: the screen may
    // be its own. The records are read again under the lock, as hooks write them.
    if !in_front(&old, &store.all()) {
        return;
    }
    let action = match change {
        Ok(action) => action,
        Err(mark) => {
            let mut marked = old;
            marked.unseen = mark;
            // Not written: the next look marks it again.
            let _ = store::write_session(file, &marked);
            return;
        }
    };
    let mut payload = serde_json::Map::new();
    if let Some(choice) = choice {
        payload.insert("question".to_string(), choice.detail().into());
        payload.insert("key".to_string(), choice.key.into());
    }
    // No hook is behind this change: the agent's process stays as recorded.
    let ctx = Context {
        agent: old.agent.clone(),
        sid: old.session_id.clone(),
        place: old.place.clone(),
        process: old.process,
        now,
        ..Context::default()
    };
    let outcome = hook::step(Some(&old), &payload, action, &ctx);
    if store::write_session(file, &outcome.state).is_err() {
        return;
    }
    if let Some(event) = &outcome.event {
        let _ = store.append_event(event);
    }
    drop(lock);
    if let Some(note) = &outcome.note {
        notify::send(note, settings);
    }
}

/// Checks, right before Enter goes to the pane of an agy session, that Enter answers
/// the question you were shown. `session` is the record just read again under the lock
/// of `store`, `shown` the question its row showed (`Session::shown_question`; empty
/// when it showed none).
///
/// - The record still shows that question ([`agy_record_shows`]).
/// - The pane shows this session ([`in_front`]) and a question of it now. The record
///   alone is not enough: since the last sweep the question may have been answered, and
///   Enter would send whatever is typed in the prompt, or replaced by another one; a
///   working record may not show its question yet.
/// - That question is the one shown, told by its key, so a request about another file
///   under the same heading is not answered; and its selected answer is the first, the
///   one a "yes" means.
///
/// A pane that cannot be read is left alone.
pub fn agy_question(
    store: &Store,
    session: &Session,
    shown: &str,
) -> Result<antigravity::Choice, String> {
    let place = &session.place;
    agy_record_shows(session, shown)?;
    if !in_front(session, &store.all()) {
        return Err(not_shown(place));
    }
    let Some(screen) = panes::screen(place) else {
        return Err(tr!(
            "could not read pane {place}",
            "не удалось прочитать панель {place}",
            "не вдалося прочитати панель {place}"
        ));
    };
    let Some(choice) = antigravity::choice(&screen) else {
        return Err(tr!(
            "the agent is not asking anything now",
            "агент сейчас ничего не спрашивает",
            "агент зараз нічого не питає"
        ));
    };
    let detail = choice.detail();
    if !session.question_key.is_empty() && choice.key != session.question_key {
        return Err(tr!(
            "the question has changed: {detail}",
            "вопрос сменился: {detail}",
            "питання змінилося: {detail}"
        ));
    }
    if choice.selected != 1 {
        return Err(tr!(
            "the cursor in pane {place} is not on the first answer: answer there",
            "курсор в панели {place} не на первом ответе: ответь там",
            "курсор у панелі {place} не на першій відповіді: дай відповідь там"
        ));
    }
    Ok(choice)
}

/// Checks again, after [`agy_question`] read the pane of an agy session `read_for`, what
/// the records decide: reading takes a while, and a hook that waited too long for the
/// lock of `store` writes without it. The record in file `path`, read once more, must
/// still be in the same place and show the question that was shown
/// ([`agy_record_shows`]), and by the records as they are now the pane must still show
/// this session alone ([`in_front`]): another conversation may have come to it.
pub fn agy_still_asked(
    store: &Store,
    path: &Path,
    read_for: &Session,
    shown: &str,
) -> Result<(), String> {
    let place = &read_for.place;
    let Some(again) = store::read_session(path) else {
        return Err(tr!(
            "this session is no longer in the list",
            "этой сессии уже нет в списке",
            "цієї сесії вже немає в списку"
        ));
    };
    if again.place != *place {
        return Err(not_shown(place));
    }
    agy_record_shows(&again, shown)?;
    if !in_front(&again, &store.all()) {
        return Err(not_shown(place));
    }
    Ok(())
}

/// "Pane `place` does not show this agy session now", in the language of the interface.
fn not_shown(place: &str) -> String {
    tr!(
        "pane {place} does not show this agy session now",
        "панель {place} сейчас показывает не эту сессию agy",
        "панель {place} зараз показує не цю сесію agy"
    )
}

/// Checks that the record of an agy session still shows the question its row showed
/// (`shown`, see [`agy_question`]):
///
/// - The session is at work: a menu on the pane of a session that is idle or done is
///   one you opened, not a question of the agent.
/// - The record shows that very question, by the start of the record, the number of
///   the question and its key (`Session::shown_question`): another process may have
///   seen another question since, the same one asked anew, or a record made anew in
///   place of a removed one.
pub fn agy_record_shows(session: &Session, shown: &str) -> Result<(), String> {
    if !matches!(session.status, Status::Working | Status::Waiting) || session.ended {
        return Err(tr!(
            "the agy session is not at work: a menu on its pane is not its question",
            "сессия agy не работает: меню в её панели — не её вопрос",
            "сесія agy не працює: меню в її панелі — не її питання"
        ));
    }
    if session.shown_question() != shown {
        let detail = &session.detail;
        return Err(tr!(
            "the question has changed since it was shown: {detail}",
            "вопрос сменился, пока был на экране: {detail}",
            "питання змінилося, поки було на екрані: {detail}"
        ));
    }
    Ok(())
}

/// Ends a turn that waited for background work as a `Stop` of the agent would: the
/// status "done" and the notification about the end of the turn. Returns whether the
/// turn was ended.
///
/// While the sweep waited for the lock, the agent may have gone on. Claude Code writes
/// the start of its own tool only to the transcript, with no hook, so the record of the
/// session is not enough: under the lock everything the decision rested on is checked
/// again (`still`, on fresh files), and the session must be untouched since the sweep
/// saw it: the same revision (`Session::rev`), still open and not accepted. A session
/// you removed from the list meanwhile (`disp ok`) stays removed. Without the lock
/// nothing is written, and the next sweep tries again: what is checked is only worth
/// anything while no one else may write.
fn finish(
    store: &Store,
    settings: &Settings,
    file: &Path,
    seen: &Session,
    now: i64,
    still: impl Fn(&Session) -> bool,
) -> bool {
    let Some(lock) = store.try_lock() else {
        return false;
    };
    let Some(old) = store::read_session(file) else {
        return false;
    };
    if !tracked(&old) || old.rev != seen.rev || old.updated != seen.updated || !still(&old) {
        return false;
    }
    // No hook is behind this end of the turn: the agent's process stays as recorded.
    let ctx = Context {
        agent: old.agent.clone(),
        sid: old.session_id.clone(),
        place: old.place.clone(),
        process: old.process,
        now,
        notify_min_sec: settings.int("DISP_NOTIFY_MIN_SEC", 120),
        ..Context::default()
    };
    // The tasks the turn never waited out are still running: the notification says how
    // many there are.
    let mut payload = serde_json::Map::new();
    if old.held > 0 {
        payload.insert("background_tasks".to_string(), old.held.into());
    }
    let mut outcome = hook::step(Some(&old), &payload, Action::Stop, &ctx);
    if old.agent == antigravity::AGENT {
        // The held turn of agy is over because nothing has moved, its subagents included.
        antigravity::children_ended(&mut outcome.state);
    }
    if store::write_session(file, &outcome.state).is_err() {
        return false;
    }
    if let Some(event) = &outcome.event {
        let _ = store.append_event(event);
    }
    drop(lock);
    if let Some(note) = &outcome.note {
        notify::send(note, settings);
    }
    true
}

impl Found {
    /// Whether the agent holds the turn of its parent: it runs in the background, it is
    /// working, and Claude Code puts an end mark on it. The others (workflow agents, old
    /// versions) get no mark, and their "working" is only a guess from how fresh the log
    /// is: the turn is not held by it.
    fn holds(&self) -> bool {
        self.marked && self.agent.background && self.agent.running
    }
}

/// A session whose agents are tracked: open and not in a container.
fn tracked(session: &Session) -> bool {
    !session.ended && !session.accepted && session.container.is_none()
}

/// The start of the current turn of the session, or without one, the start of the session
/// itself.
fn turn_start(session: &Session) -> i64 {
    session.turn_started.unwrap_or(session.started)
}

/// The agents to show: the working ones and those that worked since the start of turn
/// `turn`, by start time. All working ones stay: they show that work is going on. No more
/// finished ones stay than fit up to `KEEP`; the older ones go first.
fn keep(mut found: Vec<SubAgent>, turn: i64) -> Vec<SubAgent> {
    found.retain(|agent| agent.running || agent.updated >= turn);
    found.sort_by(|a, b| a.started.cmp(&b.started).then_with(|| a.id.cmp(&b.id)));
    let running = found.iter().filter(|agent| agent.running).count();
    let finished = found.len() - running;
    let mut extra = finished.saturating_sub(KEEP.saturating_sub(running));
    found.retain(|agent| {
        let drop = !agent.running && extra > 0;
        if drop {
            extra -= 1;
        }
        !drop
    });
    found
}

/// How many background Claude Code agents hold the turn of the session with transcript
/// `transcript` (see `Found::holds`). While they work, the turn is not over: when they
/// finish, Claude Code goes on with it by itself.
pub fn waiting_for(transcript: &str, now: i64, stale: i64) -> usize {
    if transcript.is_empty() {
        return 0;
    }
    claude_found(Path::new(transcript), now, stale)
        .iter()
        .filter(|found| found.holds())
        .count()
}

/// The subagents of the Claude Code session with transcript `transcript`.
pub fn claude(transcript: &Path, now: i64, stale: i64) -> Vec<SubAgent> {
    claude_found(transcript, now, stale)
        .into_iter()
        .map(|found| found.agent)
        .collect()
}

/// The subagents of a Claude Code session. An agent without an end mark counts as working
/// while its last record is not the end of an answer and its transcript changed no more
/// than `stale` seconds ago: this way neither the agents that get no mark nor a crashed
/// Claude Code leave agents working forever.
fn claude_found(transcript: &Path, now: i64, stale: i64) -> Vec<Found> {
    let dir = transcript.with_extension("").join("subagents");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name
                .to_str()?
                .strip_prefix("agent-")?
                .strip_suffix(".meta.json")?
                .to_string();
            claude_agent(&dir, id, now, stale)
        })
        .collect()
}

/// A Claude Code subagent by its files in the directory `dir`.
fn claude_agent(dir: &Path, id: String, now: i64, stale: i64) -> Option<Found> {
    let meta_path = dir.join(format!("agent-{id}.meta.json"));
    let meta: Value = serde_json::from_slice(&fs::read(&meta_path).ok()?).ok()?;
    let text = |key: &str| {
        meta.get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    let log = dir.join(format!("agent-{id}.jsonl"));
    let updated = modified(&log).or_else(|| modified(&meta_path)).unwrap_or(0);
    let started = created(&log)
        .or_else(|| created(&meta_path))
        .unwrap_or(updated);
    let finished = meta
        .get("finished")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let running = !finished && now - updated <= stale && !answered(&log, LOG_TAIL);
    let agent = SubAgent {
        kind: text("agentType").unwrap_or_default(),
        what: text("description")
            .or_else(|| text("name"))
            .unwrap_or_default(),
        background: text("requestShape").as_deref() == Some("background"),
        running,
        started,
        updated,
        id,
        transcript: None,
    };
    // Claude Code puts the end mark on agents started by the Agent tool: their meta.json
    // has `toolUseId`.
    let marked = meta.get("toolUseId").is_some_and(Value::is_string);
    Some(Found { agent, marked })
}

/// Whether the answer is finished: the last conversation record in the last `tail` bytes of
/// transcript `log` is a model answer with `stop_reason: end_turn`, with nothing after it.
fn answered(log: &Path, tail: u64) -> bool {
    let (lines, _) = observe::tail_lines(log, tail);
    for line in lines.iter().rev() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match record.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                let stop = record
                    .pointer("/message/stop_reason")
                    .and_then(Value::as_str);
                return stop == Some("end_turn");
            }
            Some("user") => return false,
            _ => {}
        }
    }
    false
}

/// The Codex directory: `$CODEX_HOME` or `~/.codex`.
fn codex_home() -> PathBuf {
    env_nonempty("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env_nonempty("HOME").unwrap_or_default()).join(".codex"))
}

/// The modification time of a file, unix seconds.
pub(crate) fn modified(path: &Path) -> Option<i64> {
    unix(fs::metadata(path).ok()?.modified().ok()?)
}

/// The creation time of a file, unix seconds, if the file system stores it.
pub(crate) fn created(path: &Path) -> Option<i64> {
    unix(fs::metadata(path).ok()?.created().ok()?)
}

fn unix(time: SystemTime) -> Option<i64> {
    i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;

    /// A directory with files in the system temporary directory.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("disp-agents-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            assert!(fs::create_dir_all(&dir).is_ok());
            Scratch(dir)
        }

        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            if let Some(parent) = path.parent() {
                assert!(fs::create_dir_all(parent).is_ok());
            }
            assert!(fs::write(&path, text).is_ok());
            path
        }

        /// A store in this directory; notifications are not sent.
        fn store(&self) -> (Store, Settings) {
            let conf = self.write("env", "DISP_DESKTOP=0\n");
            let state_dir = self.0.join("state");
            let store = Store::new(Paths {
                sessions: state_dir.join("sessions"),
                state_dir,
                conf_file: conf.clone(),
            });
            assert!(store.ensure_dirs().is_ok());
            (store, Settings::load(&conf))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const ANSWER: &str = r#"{"type":"assistant","message":{"stop_reason":"end_turn"}}"#;
    const TOOL: &str = r#"{"type":"assistant","message":{"stop_reason":"tool_use"}}"#;

    /// The transcript of session `s1`, which has finished its answer, and its subagents:
    /// `(id, meta.json, last transcript record)`.
    fn claude_session(scratch: &Scratch, agents: &[(&str, &str, &str)]) -> PathBuf {
        let transcript = scratch.write(
            "proj/s1.jsonl",
            &format!("{{\"type\":\"user\"}}\n{ANSWER}\n"),
        );
        for (id, meta, last) in agents {
            scratch.write(&format!("proj/s1/subagents/agent-{id}.meta.json"), meta);
            scratch.write(
                &format!("proj/s1/subagents/agent-{id}.jsonl"),
                &format!("{{\"type\":\"user\"}}\n{last}\n"),
            );
        }
        scratch.write("proj/s1/subagents/agent-bad.meta.json", "{не json");
        transcript
    }

    /// A background agent of the Agent tool is working; an ordinary one has finished; a
    /// workflow agent without marks is working, and the same kind that has already answered
    /// is not.
    const MIXED: [(&str, &str, &str); 4] = [
        (
            "a1",
            r#"{"agentType":"general-purpose","description":"Survey wiki","requestShape":"background","toolUseId":"toolu_1"}"#,
            TOOL,
        ),
        (
            "a2",
            r#"{"agentType":"Explore","description":"Find icons","requestShape":"foreground","toolUseId":"toolu_2","finished":true}"#,
            ANSWER,
        ),
        (
            "a3",
            r#"{"agentType":"general-purpose","name":"/code-review 61","requestShape":"background"}"#,
            TOOL,
        ),
        (
            "a4",
            r#"{"agentType":"general-purpose","name":"/code-review 62","requestShape":"background"}"#,
            ANSWER,
        ),
    ];

    #[test]
    fn claude_agents_come_from_their_meta_files() {
        let scratch = Scratch::new("claude");
        let transcript = claude_session(&scratch, &MIXED);
        let now = modified(&transcript).unwrap_or(0);
        let mut agents = claude(&transcript, now, 1800);
        agents.sort_by(|a, b| a.id.cmp(&b.id));
        let summary: Vec<(&str, &str, &str, bool, bool)> = agents
            .iter()
            .map(|a| {
                (
                    a.id.as_str(),
                    a.kind.as_str(),
                    a.what.as_str(),
                    a.background,
                    a.running,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("a1", "general-purpose", "Survey wiki", true, true),
                ("a2", "Explore", "Find icons", false, false),
                ("a3", "general-purpose", "/code-review 61", true, true),
                ("a4", "general-purpose", "/code-review 62", true, false),
            ]
        );
        // Only an agent that Claude Code will put an end mark on holds the turn.
        let path = transcript.to_string_lossy();
        assert_eq!(waiting_for(&path, now, 1800), 1);
        // An agent silent for long is no longer working.
        assert_eq!(waiting_for(&path, now + 3600, 1800), 0);
        assert_eq!(waiting_for("", now, 1800), 0);
        assert!(claude(&scratch.0.join("proj/none.jsonl"), now, 1800).is_empty());
    }

    #[test]
    fn list_keeps_this_turn_and_every_running_agent() {
        let agent = |id: &str, running: bool, started: i64, updated: i64| SubAgent {
            id: id.to_string(),
            running,
            started,
            updated,
            ..SubAgent::default()
        };
        let found = vec![
            agent("late", false, 300, 400),
            agent("old", false, 10, 20),
            agent("long", true, 5, 30),
            agent("early", false, 150, 250),
        ];
        let ids: Vec<String> = keep(found, 200).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["long", "early", "late"]);

        // A working agent among twenty finished ones, started in the same second.
        let mut crowd: Vec<SubAgent> = (1..=20)
            .map(|n| agent(&format!("{n:03}-done"), false, 100, 150))
            .collect();
        crowd.push(agent("000-running", true, 100, 150));
        let kept = keep(crowd, 0);
        assert_eq!(kept.len(), KEEP);
        assert!(kept.iter().any(|a| a.id == "000-running"));
        assert_eq!(kept.iter().filter(|a| !a.running).count(), KEEP - 1);

        // More working agents than the limit: all of them stay.
        let many: Vec<SubAgent> = (0..30)
            .map(|n| agent(&format!("{n:02}"), true, n, n))
            .collect();
        assert_eq!(keep(many, 0).len(), 30);
    }

    fn held_session(transcript: &Path, now: i64) -> Session {
        Session {
            agent: "claude".to_string(),
            session_id: "s1".to_string(),
            status: Status::Working,
            place: "zellij:dev#4".to_string(),
            started: now - 900,
            turn_started: Some(now - 900),
            updated: now - 600,
            awaiting: Some(now - 600),
            transcript: Some(transcript.to_string_lossy().into_owned()),
            ..Session::default()
        }
    }

    /// A Codex session whose child thread `thread` asked in turn `turn` (none: a request
    /// recorded before turns were kept), with the session's own turn over.
    fn codex_asking(id: &str, thread: &str, turn: Option<&str>, now: i64) -> Session {
        let detail = format!("permission for {thread}: Bash");
        let mut session = Session {
            agent: "codex".to_string(),
            session_id: id.to_string(),
            status: Status::Waiting,
            detail: detail.clone(),
            turn_over: true,
            turn_started: Some(now - 300),
            done_at: Some(now - 60),
            updated: now - 60,
            ..Session::default()
        };
        session.asks.insert(thread.to_string(), detail);
        if let Some(turn) = turn {
            session
                .ask_turns
                .insert(thread.to_string(), turn.to_string());
        }
        session
    }

    #[test]
    fn a_codex_turn_that_ended_without_a_hook_ends_by_its_rollout() {
        let scratch = Scratch::new("codexturnend");
        let (store, settings) = scratch.store();
        let now = 2_000_000_000;
        let resets = now + 3_600;
        let line =
            |payload: String| format!(r#"{{"type":"event_msg","payload":{payload}}}"#) + "\n";
        let spent_until = |at: i64| {
            line(format!(
                r#"{{"type":"token_count","rate_limits":{{"primary":{{"used_percent":100.0,"resets_at":{at}}}}}}}"#
            ))
        };
        let spent = spent_until(resets);
        let complete = |turn: &str, error: &str| {
            line(format!(
                r#"{{"type":"task_complete","turn_id":"{turn}","last_agent_message":null,"error":{error}}}"#
            ))
        };
        let limit = r#"{"message":"You've hit your usage limit.","codex_error_info":"usage_limit_exceeded"}"#;
        let start = |turn: &str| line(format!(r#"{{"type":"task_started","turn_id":"{turn}"}}"#));
        let cases = [
            // The usage limit was spent in the middle of the turn.
            (
                "limit",
                "t1",
                start("t1") + &spent + &complete("t1", limit),
                60,
            ),
            // Another turn of the session ended; this one goes on.
            (
                "other",
                "t2",
                start("t0") + &complete("t0", limit) + &start("t2"),
                60,
            ),
            // The session said something a moment ago: its hooks are still coming.
            ("fresh", "t3", start("t3") + &complete("t3", limit), 2),
            // A turn that completed without the hook of its end.
            ("done", "t4", start("t4") + &complete("t4", "null"), 60),
            (
                "broken",
                "t5",
                start("t5") + &complete("t5", r#""stream disconnected""#),
                60,
            ),
            // The limit was counted as spent until a time that has passed.
            (
                "stale",
                "t7",
                start("t7") + &spent_until(now - 3_600) + &complete("t7", limit),
                60,
            ),
            // Two limits are spent and the failure names none: its own words tell when.
            (
                "said",
                "t8",
                start("t8")
                    + &spent_until(now + 60)
                    + &line(format!(
                        r#"{{"type":"token_count","rate_limits":{{"limit_id":"premium","primary":{{"used_percent":100.0,"resets_at":{resets}}}}}}}"#
                    ))
                    + &complete(
                        "t8",
                        r#"{"message":"You've hit your usage limit. Try again at 9:49 AM.","codex_error_info":"usage_limit_exceeded"}"#,
                    ),
                60,
            ),
        ];
        for (id, turn, log, quiet) in &cases {
            let rollout = scratch.write(&format!("codex/rollout-{id}.jsonl"), log);
            let session = Session {
                agent: "codex".to_string(),
                session_id: (*id).to_string(),
                status: Status::Working,
                turn_id: (*turn).to_string(),
                turn_started: Some(now - 600),
                started: now - 900,
                updated: now - quiet,
                transcript: Some(rollout.display().to_string()),
                ..Session::default()
            };
            assert!(store::write_session(&store.session_file("codex", id), &session).is_ok());
        }
        // The session ended its turn with the hook while a child agent asked: it waits
        // for the child, and the end of its own turn in the rollout is not news.
        let over = Session {
            agent: "codex".to_string(),
            session_id: "over".to_string(),
            status: Status::Waiting,
            turn_over: true,
            asks: [("child-1".to_string(), "permission".to_string())].into(),
            turn_id: "t6".to_string(),
            turn_started: Some(now - 600),
            done_at: Some(now - 60),
            started: now - 900,
            updated: now - 60,
            rev: 4,
            transcript: Some(
                scratch
                    .write(
                        "codex/rollout-over.jsonl",
                        &(start("t6") + &complete("t6", "null")),
                    )
                    .display()
                    .to_string(),
            ),
            ..Session::default()
        };
        assert!(store::write_session(&store.session_file("codex", "over"), &over).is_ok());
        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        let state = |id: &str| {
            let session = store::read_session(&store.session_file("codex", id)).unwrap_or_default();
            (session.status, session.detail)
        };
        let waits = store::read_session(&store.session_file("codex", "over")).unwrap_or_default();
        assert_eq!(
            (waits.status, waits.rev, waits.done_at, waits.updated),
            (Status::Waiting, 4, Some(now - 60), now - 60)
        );
        assert_eq!(
            state("stale"),
            (
                Status::Error,
                failure_text("", "usage_limit_exceeded", None)
            )
        );
        assert_eq!(
            state("said"),
            (
                Status::Error,
                failure_text("", "usage_limit_exceeded", Some("9:49 AM"))
            )
        );
        let until = crate::text::local_time(resets, "%d.%m %H:%M");
        let (status, detail) = state("limit");
        assert_eq!(status, Status::Error);
        assert!(detail.contains(&until), "{detail}");
        assert_eq!(state("other").0, Status::Working);
        assert_eq!(state("fresh").0, Status::Working);
        assert_eq!(state("done").0, Status::Done);
        assert_eq!(
            state("broken"),
            (Status::Error, "stream disconnected".to_string())
        );
    }

    #[test]
    fn a_request_of_a_codex_thread_closes_with_its_own_turn() {
        let scratch = Scratch::new("codexask");
        let (store, settings) = scratch.store();
        let event = |kind: &str, turn: &str| {
            format!(r#"{{"type":"event_msg","payload":{{"type":"{kind}","turn_id":"{turn}"}}}}"#)
                + "\n"
        };
        let day = "codex/sessions/2026/12/07";
        let rollout = |thread: &str, parent: &str, events: &[(&str, &str)]| {
            let mut text = format!(
                concat!(
                    r#"{{"type":"session_meta","payload":{{"id":"{thread}","source":{{"subagent":"#,
                    r#"{{"thread_spawn":{{"parent_thread_id":"{parent}","agent_nickname":"{thread}"}}}}}}}}}}"#,
                    "\n"
                ),
                thread = thread,
                parent = parent,
            );
            // A child's rollout starts with the history of its parent, turns included.
            text += &event("task_complete", "parent-turn");
            for (kind, turn) in events {
                text += &event(kind, turn);
            }
            scratch.write(
                &format!("{day}/rollout-2026-12-07T08-47-26-{thread}.jsonl"),
                &text,
            )
        };
        let log = rollout(
            "c36-abort",
            "p36-abort",
            &[("task_started", "a1"), ("turn_aborted", "a1")],
        );
        // The turn of the request was aborted and the next one started before the sweep.
        rollout(
            "c36-next",
            "p36-next",
            &[
                ("task_started", "n1"),
                ("turn_aborted", "n1"),
                ("task_started", "n2"),
            ],
        );
        // The request came in turn e2, which the rollout does not show yet.
        rollout(
            "c36-early",
            "p36-early",
            &[("task_started", "e1"), ("task_complete", "e1")],
        );
        // A grandchild: its rollout names the child that started it, not the session.
        rollout(
            "g36-deep",
            "c36-middle",
            &[("task_started", "g1"), ("turn_aborted", "g1")],
        );
        rollout(
            "c36-legacy",
            "p36-legacy",
            &[("task_started", "l1"), ("turn_aborted", "l1")],
        );
        let now = modified(&log).unwrap_or(0);
        let cases = [
            ("p36-abort", "c36-abort", Some("a1")),
            ("p36-next", "c36-next", Some("n1")),
            ("p36-early", "c36-early", Some("e2")),
            ("p36-deep", "g36-deep", Some("g1")),
            ("p36-legacy", "c36-legacy", None),
        ];
        for (id, thread, turn) in cases {
            let file = store.session_file("codex", id);
            assert!(store::write_session(&file, &codex_asking(id, thread, turn, now)).is_ok());
        }
        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        let state = |id: &str| {
            let session = store::read_session(&store.session_file("codex", id)).unwrap_or_default();
            (session.status, session.asks.len(), session.ask_turns.len())
        };
        assert_eq!(state("p36-abort"), (Status::Done, 0, 0));
        assert_eq!(state("p36-next"), (Status::Done, 0, 0));
        assert_eq!(state("p36-early"), (Status::Waiting, 1, 1));
        assert_eq!(state("p36-deep"), (Status::Done, 0, 0));
        assert_eq!(state("p36-legacy"), (Status::Waiting, 1, 0));
        // The rollout grows: turn e2 starts and is aborted, and its request closes.
        let early = scratch
            .0
            .join(format!("{day}/rollout-2026-12-07T08-47-26-c36-early.jsonl"));
        let grown = fs::read_to_string(&early).unwrap_or_default()
            + &event("task_started", "e2")
            + &event("turn_aborted", "e2");
        assert!(fs::write(&early, grown).is_ok());
        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        assert_eq!(state("p36-early"), (Status::Done, 0, 0));
    }

    #[test]
    fn a_request_closes_by_whichever_rollout_of_the_thread_ends_its_turn() {
        let scratch = Scratch::new("codexrollouts");
        let (store, settings) = scratch.store();
        let codex = scratch.0.join("codex");
        let event = |kind: &str, turn: &str| {
            format!(r#"{{"type":"event_msg","payload":{{"type":"{kind}","turn_id":"{turn}"}}}}"#)
                + "\n"
        };
        let started = |turn: &str| event("task_started", turn);
        let now = 2_000_000_000;
        let ask = |id: &str, thread: &str, turn: &str| {
            let file = store.session_file("codex", id);
            assert!(
                store::write_session(&file, &codex_asking(id, thread, Some(turn), now)).is_ok()
            );
        };
        // A revert goes on in a new rollout of the thread; the abort is there.
        scratch.write(
            "codex/sessions/2026/12/07/rollout-2026-12-07T08-47-26-c36-rev.jsonl",
            &started("rv1"),
        );
        scratch.write(
            "codex/sessions/2026/12/08/rollout-2026-12-08T09-00-00-c36-rev_r36-again.jsonl",
            &(started("rv1") + &event("turn_aborted", "rv1")),
        );
        ask("p36-rev", "c36-rev", "rv1");
        // An archived thread: its rollouts are all in archived_sessions.
        scratch.write(
            "codex/archived_sessions/rollout-2026-12-07T08-47-26-c36-arch.jsonl",
            &(started("ar1") + &event("turn_aborted", "ar1")),
        );
        ask("p36-arch", "c36-arch", "ar1");
        // Another thread whose id only starts like it does not count.
        scratch.write(
            "codex/sessions/2026/12/07/rollout-2026-12-07T08-47-26-c36-arch2.jsonl",
            &event("turn_aborted", "ar2"),
        );
        ask("p36-arch2", "c36-arch", "ar2");
        // A thread of real Codex, with the day of its making in its id (a UUIDv7).
        let real = "01a24f41-de3c-7091-a8f2-7bb0c6c0fa9a";
        scratch.write(
            &format!("codex/sessions/2026/12/07/rollout-2026-12-07T08-47-26-{real}.jsonl"),
            &(started("re1") + &event("turn_aborted", "re1")),
        );
        ask("p36-real", real, "re1");
        // A last message longer than what is kept of a line, and the output of a tool
        // that quotes the end of the turn without being one.
        let quoted = format!(
            r#"{{"type":"response_item","payload":{{"type":"function_call_output","output":"{}{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"turn_aborted\",\"turn_id\":\"lg1\"}}}}"}}}}"#,
            "x".repeat(100_000)
        ) + "\n";
        let long = "codex/sessions/2026/12/07/rollout-2026-12-07T08-47-26-c36-long.jsonl";
        let log = scratch.write(long, &(started("lg1") + &quoted));
        ask("p36-long", "c36-long", "lg1");
        // Rollouts Codex compressed, in both folders, with nothing plain beside them.
        let compressed = |path: &str, text: String| {
            let packed = ruzstd::encoding::compress_to_vec(
                text.as_bytes(),
                ruzstd::encoding::CompressionLevel::Fastest,
            );
            let path = codex.join(path);
            assert!(fs::create_dir_all(path.parent().unwrap_or(&codex)).is_ok());
            assert!(fs::write(&path, packed).is_ok());
        };
        compressed(
            "sessions/2026/12/07/rollout-2026-12-07T08-47-26-c36-zst.jsonl.zst",
            started("zs1") + &quoted + &event("turn_aborted", "zs1"),
        );
        ask("p36-zst", "c36-zst", "zs1");
        compressed(
            "archived_sessions/rollout-2026-12-07T08-47-26-c36-zarch.jsonl.zst",
            started("za1") + &event("task_complete", "za1"),
        );
        ask("p36-zarch", "c36-zarch", "za1");
        // A rollout read once and then moved to the archive, where the turn ends.
        let moving = scratch.write(
            "codex/sessions/2026/12/07/rollout-2026-12-07T08-47-26-c36-move.jsonl",
            &started("mv1"),
        );
        ask("p36-move", "c36-move", "mv1");

        sweep_at(&store, &settings, now, &codex);
        let state = |id: &str| {
            let session = store::read_session(&store.session_file("codex", id)).unwrap_or_default();
            (session.status, session.asks.len())
        };
        assert_eq!(state("p36-rev"), (Status::Done, 0));
        assert_eq!(state("p36-arch"), (Status::Done, 0));
        assert_eq!(state("p36-arch2"), (Status::Waiting, 1));
        assert_eq!(state("p36-real"), (Status::Done, 0));
        assert_eq!(state("p36-long"), (Status::Waiting, 1));
        assert_eq!(state("p36-move"), (Status::Waiting, 1));
        assert_eq!(state("p36-zst"), (Status::Done, 0));
        assert_eq!(state("p36-zarch"), (Status::Done, 0));

        let ended = format!(
            r#"{{"type":"event_msg","payload":{{"type":"task_complete","turn_id":"lg1","last_agent_message":"{}"}}}}"#,
            "y".repeat(100_000)
        ) + "\n";
        let grown = fs::read_to_string(&log).unwrap_or_default() + &ended;
        assert!(fs::write(&log, grown).is_ok());
        let archived = codex.join("archived_sessions/rollout-2026-12-07T08-47-26-c36-move.jsonl");
        assert!(fs::rename(&moving, &archived).is_ok());
        let grown =
            fs::read_to_string(&archived).unwrap_or_default() + &event("turn_aborted", "mv1");
        assert!(fs::write(&archived, grown).is_ok());
        sweep_at(&store, &settings, now, &codex);
        assert_eq!(state("p36-long"), (Status::Done, 0));
        assert_eq!(state("p36-move"), (Status::Done, 0));
    }

    #[test]
    fn a_request_made_since_the_sweep_looked_stays_open() {
        let scratch = Scratch::new("codexask2");
        let (store, _) = scratch.store();
        let file = store.session_file("codex", "p36-same");
        // The sweep saw turn s1 of the thread aborted; meanwhile, in the same second, the
        // thread asked again in turn s2.
        let fresh = codex_asking("p36-same", "c36-same", Some("s2"), 1000);
        assert!(store::write_session(&file, &fresh).is_ok());
        close_asks(
            &store,
            &file,
            &[("c36-same".to_string(), "s1".to_string())],
            940,
        );
        let kept = store::read_session(&file).unwrap_or_default();
        assert_eq!((kept.status, kept.asks.len()), (Status::Waiting, 1));
        // The request the sweep judged closes, and the count of subagents stays.
        let mut judged = codex_asking("p36-same", "c36-same", Some("s1"), 1000);
        judged.subagents = 2;
        assert!(store::write_session(&file, &judged).is_ok());
        close_asks(
            &store,
            &file,
            &[("c36-same".to_string(), "s1".to_string())],
            940,
        );
        let closed = store::read_session(&file).unwrap_or_default();
        assert_eq!(
            (closed.status, closed.asks.len(), closed.subagents),
            (Status::Done, 0, 2)
        );
    }

    /// A Codex session in pane 3 of zellij session `dev` that waits for an answer to its
    /// own request, made at 1000.400.
    fn codex_waiting(id: &str) -> Session {
        let mut session = Session {
            agent: "codex".to_string(),
            session_id: id.to_string(),
            place: "zellij:dev#3".to_string(),
            status: Status::Waiting,
            detail: "permission: Bash".to_string(),
            turn_id: "t1".to_string(),
            turn_started: Some(900),
            updated: 1000,
            rev: 7,
            asked_ms: Some(1_000_400),
            ..Session::default()
        };
        session
            .asks
            .insert(String::new(), "permission: Bash".to_string());
        session.ask_turns.insert(String::new(), "t1".to_string());
        session
    }

    fn report(state: &str, app: &str, at_ms: i64) -> panes::Report {
        panes::Report {
            state: state.to_string(),
            app: app.to_string(),
            at_ms,
        }
    }

    #[test]
    fn codex_working_after_its_request_has_had_the_request_answered() {
        let seen = codex_waiting("p39-ans");
        let all = vec![(PathBuf::from("a.json"), seen.clone())];
        assert!(answerable(&seen, &all));
        // Codex works again, reported after the request, in the same second too.
        assert!(answered_by(&seen, &report("working", "codex", 1_000_401)));
        assert!(answered_by(&seen, &report("working", "codex", 1_300_000)));
        // A report from before the request, or from its very moment, is not an answer.
        assert!(!answered_by(&seen, &report("working", "codex", 1_000_400)));
        assert!(!answered_by(&seen, &report("working", "codex", 1_000_100)));
        // Hooks of a child agent changed the record since: the request is the same.
        let mut later = seen.clone();
        later.updated = 1012;
        later.rev = 9;
        assert!(answered_by(&later, &report("working", "codex", 1_000_900)));
        // A request recorded without its moment waits for the next hook.
        let mut unknown = seen.clone();
        unknown.asked_ms = None;
        assert!(!answered_by(
            &unknown,
            &report("working", "codex", 1_300_000)
        ));
        // While the request is open Codex reports it blocked; the end of a turn is for the
        // hooks and the rollout to tell.
        assert!(!answered_by(&seen, &report("blocked", "codex", 1_002_000)));
        assert!(!answered_by(&seen, &report("done", "codex", 1_002_000)));
        // Another program in the pane says nothing of this session.
        assert!(!answered_by(
            &seen,
            &report("working", "claude-code", 1_002_000)
        ));
        assert!(!answered_by(&seen, &report("working", "", 1_002_000)));
        // Claude Code reports by its own name.
        let mut claude = seen.clone();
        claude.agent = "claude".to_string();
        assert!(answerable(
            &claude,
            &[(PathBuf::from("c.json"), claude.clone())]
        ));
        assert!(answered_by(
            &claude,
            &report("working", "claude-code", 1_002_000)
        ));
        assert!(!answered_by(
            &claude,
            &report("working", "codex", 1_002_000)
        ));

        let not = |change: &dyn Fn(&mut Session)| {
            let mut other = seen.clone();
            change(&mut other);
            !answerable(&other, &[(PathBuf::from("a.json"), other.clone())])
        };
        // A child agent asks too: its request closes by its own turn.
        assert!(not(&|s| {
            s.asks.insert("child-1".to_string(), "x".to_string());
        }));
        // The session waits for a child after its own turn ended.
        assert!(not(&|s| s.turn_over = true));
        // Not waiting, waiting for nothing, not in a zellij pane, another agent.
        assert!(not(&|s| s.status = Status::Working));
        assert!(not(&|s| s.asks.clear()));
        assert!(not(&|s| s.place = "vscode".to_string()));
        assert!(not(&|s| s.agent = "gemini".to_string()));
        assert!(not(&|s| s.agent = antigravity::AGENT.to_string()));
        // Another open session in the same pane: the report may be its own.
        let mut other = seen.clone();
        other.session_id = "p39-other".to_string();
        other.status = Status::Working;
        other.asks.clear();
        let shared = vec![
            (PathBuf::from("a.json"), seen.clone()),
            (PathBuf::from("b.json"), other),
        ];
        assert!(!answerable(&seen, &shared));
    }

    #[test]
    fn a_claude_command_started_after_the_request_answers_it() {
        let mut seen = codex_waiting("p39-cmd");
        seen.agent = "claude".to_string();
        seen.place = "vscode".to_string();
        seen.asked_command = Some(procs::command_digest("make check"));
        assert!(answerable_by_command(&seen));
        let not = |change: &dyn Fn(&mut Session)| {
            let mut other = seen.clone();
            change(&mut other);
            !answerable_by_command(&other)
        };
        // Codex commands are not tied to the record; a request without its moment, of a
        // child agent too, or while a subagent works, is left to the hooks.
        assert!(not(&|s| s.agent = "codex".to_string()));
        assert!(not(&|s| s.asked_ms = None));
        // A request for another tool than Bash starts no command.
        assert!(not(&|s| s.asked_command = None));
        assert!(not(&|s| s.status = Status::Working));
        assert!(not(&|s| s.turn_over = true));
        assert!(not(&|s| {
            s.asks.insert("child-1".to_string(), "x".to_string());
        }));
        assert!(not(&|s| s.subagents = 1));
        assert!(not(&|s| {
            s.agents.push(SubAgent {
                id: "a1".to_string(),
                running: true,
                ..SubAgent::default()
            });
        }));
        let mut finished = seen.clone();
        finished.agents.push(SubAgent {
            id: "a1".to_string(),
            ..SubAgent::default()
        });
        assert!(answerable_by_command(&finished));

        let proc = crate::fakeproc::FakeProc::new("claude-answer");
        assert!(fs::write(proc.root.join("uptime"), "1000.00 3000.00\n").is_ok());
        let env = ["CLAUDE_CODE_SESSION_ID=p39-cmd", "CLAUDE_PID=100"];
        proc.add_at(100, 1, &["claude"], "/w", &[], 50);
        let command = "source /home/u/.claude/shell-snapshots/snapshot-zsh-1.sh 2>/dev/null \
            || true && eval 'make check' < /dev/null";
        // Started as the snapshot was taken.
        proc.add_at(
            120,
            100,
            &["/usr/bin/zsh", "-c", command],
            "/w",
            &env,
            100_000,
        );
        let procs = procs::Procs::scan_in(&proc.root, 100);
        let mut early = seen.clone();
        early.asked_ms = Some(0);
        assert!(answered_by_command(&early, &procs));
        let mut late = seen.clone();
        late.asked_ms = Some(i64::MAX / 2);
        assert!(!answered_by_command(&late, &procs));
        let mut unknown = seen.clone();
        unknown.asked_ms = None;
        assert!(!answered_by_command(&unknown, &procs));
        // The command that started is not the one asked for, or none was.
        let mut other = early.clone();
        other.asked_command = Some(procs::command_digest("make lint"));
        assert!(!answered_by_command(&other, &procs));
        let mut edit = early.clone();
        edit.asked_command = None;
        assert!(!answered_by_command(&edit, &procs));
    }

    #[test]
    fn a_blocked_report_of_the_agent_outweighs_its_commands() {
        let mut seen = codex_waiting("p39-blocked");
        seen.agent = "claude".to_string();
        let blocked =
            |state: &str, app: &str, at: i64| still_blocked(&seen, &report(state, app, at));
        // Whenever it came: Claude Code may report before its hook records the request.
        assert!(blocked("blocked", "claude-code", 1_000_300));
        assert!(blocked("blocked", "claude-code", 1_000_900));
        assert!(!blocked("working", "claude-code", 1_000_900));
        assert!(!blocked("blocked", "codex", 1_000_900));
        assert!(!blocked("blocked", "", 1_000_900));

        // The listing of its zellij is read even when the pane may show another session,
        // and the report cannot tell the answer.
        seen.asked_command = Some(procs::command_digest("make check"));
        let mut bystander = codex_waiting("p39-bystander");
        bystander.status = Status::Working;
        bystander.asks.clear();
        let all = vec![
            (PathBuf::from("a.json"), seen.clone()),
            (PathBuf::from("b.json"), bystander),
        ];
        assert!(!answerable(&seen, &all));
        assert_eq!(reported(&all, &all), HashSet::from(["dev".to_string()]));
        seen.asked_command = None;
        let all = vec![(PathBuf::from("a.json"), seen.clone()), all[1].clone()];
        assert!(reported(&all, &all).is_empty());
    }

    /// A Claude Code session at work in pane `dev#3`, its record last changed in second
    /// 1000.
    fn claude_working(id: &str) -> Session {
        let mut session = codex_waiting(id);
        session.agent = "claude".to_string();
        session.status = Status::Working;
        session.turn_id.clear();
        session.asks.clear();
        session.ask_turns.clear();
        session.asked_ms = None;
        session
    }

    #[test]
    fn an_idle_report_in_the_middle_of_a_turn_tells_it_stopped() {
        // The turn began in second 900, the record last changed in second 1000.
        let seen = claude_working("p41-esc");
        let stopped = |seen: &Session, state: &str, app: &str, at: i64, now: i64| {
            stopped_by(seen, &report(state, app, at), now)
        };
        assert!(stopped(&seen, "idle", "claude-code", 1_001_000, 1_003_000));
        // A hook within the turn, a late one of a child agent say, does not move the
        // bound: the report came before it.
        assert!(stopped(&seen, "idle", "claude-code", 901_000, 1_003_000));
        // In the second the turn began in: agy reports idle as a turn begins, and the
        // hook that began it came in that second. Before it: the idle of the start.
        assert!(!stopped(&seen, "idle", "claude-code", 900_999, 1_010_000));
        assert!(!stopped(&seen, "idle", "claude-code", 800_000, 1_010_000));
        // A record that has no start of its turn: its last change is the bound.
        let mut unknown = seen.clone();
        unknown.turn_started = None;
        assert!(!stopped(
            &unknown,
            "idle",
            "claude-code",
            1_000_999,
            1_010_000
        ));
        assert!(stopped(
            &unknown,
            "idle",
            "claude-code",
            1_001_000,
            1_010_000
        ));
        // Not kept for long enough yet: working may replace it.
        assert!(!stopped(&seen, "idle", "claude-code", 1_001_000, 1_002_999));
        for state in ["working", "done", "blocked", "error"] {
            assert!(!stopped(&seen, state, "claude-code", 1_001_000, 1_010_000));
        }
        // The report of another program in the pane.
        assert!(!stopped(&seen, "idle", "antigravity", 1_001_000, 1_010_000));
        assert!(!stopped(&seen, "idle", "", 1_001_000, 1_010_000));

        let mut agy = seen.clone();
        agy.agent = antigravity::AGENT.to_string();
        assert!(stopped(&agy, "idle", "antigravity", 1_001_000, 1_003_000));
        assert!(!stopped(&agy, "idle", "claude-code", 1_001_000, 1_003_000));
        // Codex writes an aborted turn to its rollout.
        let mut codex = seen.clone();
        codex.agent = "codex".to_string();
        assert!(!stopped(&codex, "idle", "codex", 1_001_000, 1_003_000));
    }

    #[test]
    fn a_session_at_work_in_front_of_its_pane_is_watched_for_escape() {
        let seen = claude_working("p41-front");
        let alone = |session: &Session| vec![(PathBuf::from("a.json"), session.clone())];
        let watched = |change: &dyn Fn(&mut Session)| {
            let mut session = seen.clone();
            change(&mut session);
            stoppable(&session, &alone(&session))
        };
        assert!(watched(&|_| {}));
        assert!(watched(&|s| s.status = Status::Waiting));
        assert!(watched(&|s| s.agent = antigravity::AGENT.to_string()));
        for status in [Status::Idle, Status::Done, Status::Error] {
            assert!(!watched(&|s| s.status = status));
        }
        assert!(!watched(&|s| s.ended = true));
        // Its own turn is over, and it waits only for a child agent.
        assert!(!watched(&|s| {
            s.status = Status::Waiting;
            s.turn_over = true;
            s.asks
                .insert("child-1".to_string(), "permission for x: Read".to_string());
        }));
        assert!(!watched(&|s| s.place = "vscode".to_string()));
        assert!(!watched(&|s| s.agent = "codex".to_string()));

        // Another open session in the pane: the report may be its own.
        let mut other = seen.clone();
        other.session_id = "p41-other".to_string();
        let both = vec![
            (PathBuf::from("a.json"), seen.clone()),
            (PathBuf::from("b.json"), other),
        ];
        assert!(!stoppable(&seen, &both));

        // The listing of its zellij is read for it.
        assert_eq!(
            reported(&alone(&seen), &alone(&seen)),
            HashSet::from(["dev".to_string()])
        );
        let mut done = seen.clone();
        done.status = Status::Done;
        assert!(reported(&alone(&done), &alone(&done)).is_empty());
    }

    #[test]
    fn a_turn_stopped_with_escape_ends_as_interrupted() {
        let scratch = Scratch::new("escape");
        let (store, settings) = scratch.store();
        let file = store.session_file("agy", "p41-agy");
        let mut seen = claude_working("p41-agy");
        seen.agent = antigravity::AGENT.to_string();
        seen.agents.push(SubAgent {
            id: "c1".to_string(),
            running: true,
            ..SubAgent::default()
        });
        assert!(store::write_session(&file, &seen).is_ok());
        end_turn(
            &store,
            &settings,
            &file,
            &seen,
            &observe::TurnEnd::Aborted,
            1005,
            &|old: &Session| stoppable(old, &store.all()),
        );
        let ended = store::read_session(&file).unwrap_or_default();
        assert_eq!(ended.status, Status::Done);
        assert_eq!(
            ended.detail,
            tr!("turn interrupted", "ход прерван", "хід перервано")
        );
        // Escape stops the subagents with the turn.
        assert!(!ended.agents.iter().any(|agent| agent.running));
        assert!(!ended.accepted);

        // Another session came to the pane while the sweep read it: the report may be
        // its own, and the turn stays.
        assert!(store::write_session(&file, &seen).is_ok());
        let other = store.session_file("claude", "p41-came");
        let mut came = claude_working("p41-came");
        came.status = Status::Idle;
        assert!(store::write_session(&other, &came).is_ok());
        end_turn(
            &store,
            &settings,
            &file,
            &seen,
            &observe::TurnEnd::Aborted,
            1005,
            &|old: &Session| stoppable(old, &store.all()),
        );
        assert_eq!(
            store::read_session(&file).unwrap_or_default().status,
            Status::Working
        );
        assert!(fs::remove_file(&other).is_ok());

        // A record changed since the sweep read it is left alone.
        let mut newer = seen.clone();
        newer.rev += 1;
        assert!(store::write_session(&file, &newer).is_ok());
        end_turn(
            &store,
            &settings,
            &file,
            &seen,
            &observe::TurnEnd::Aborted,
            1005,
            &|old: &Session| stoppable(old, &store.all()),
        );
        assert_eq!(
            store::read_session(&file).unwrap_or_default().status,
            Status::Working
        );

        // A background agent of Claude Code asked, and Escape stopped the turn of the
        // session itself: the agent's request stays, the session's own is declined.
        let file = store.session_file("claude", "p41-child");
        let mut seen = claude_working("p41-child");
        seen.place = "zellij:dev#9".to_string();
        seen.status = Status::Waiting;
        seen.subagents = 2;
        seen.asks
            .insert(String::new(), "permission: Bash".to_string());
        seen.asks
            .insert("child-1".to_string(), "permission for x: Read".to_string());
        assert!(store::write_session(&file, &seen).is_ok());
        end_turn(
            &store,
            &settings,
            &file,
            &seen,
            &observe::TurnEnd::Aborted,
            1005,
            &|old: &Session| stoppable(old, &store.all()),
        );
        let waits = store::read_session(&file).unwrap_or_default();
        assert_eq!(
            (waits.status, waits.turn_over, waits.done_at),
            (Status::Waiting, true, Some(1005))
        );
        assert_eq!(waits.asks.keys().collect::<Vec<_>>(), ["child-1"]);
        assert_eq!(waits.detail, "permission for x: Read");
        // The background agents go on, and stay counted.
        assert_eq!(waits.subagents, 2);
        // It waited before and waits on: the journal gets no change.
        let journal = |store: &Store| {
            fs::read_to_string(store.paths.events())
                .unwrap_or_default()
                .lines()
                .filter(|line| line.contains("p41-child"))
                .count()
        };
        assert_eq!(journal(&store), 0);
        // Without a request of a child agent the turn is simply interrupted.
        seen.asks.shift_remove("child-1");
        assert!(store::write_session(&file, &seen).is_ok());
        end_turn(
            &store,
            &settings,
            &file,
            &seen,
            &observe::TurnEnd::Aborted,
            1005,
            &|old: &Session| stoppable(old, &store.all()),
        );
        let done = store::read_session(&file).unwrap_or_default();
        assert_eq!(
            (done.status, done.asks.len(), done.turn_over, done.subagents),
            (Status::Done, 0, false, 2)
        );
        assert_eq!(journal(&store), 1);

        // In the next turn the session asks to run a command: one of its agents may run
        // the same, so its commands do not answer the request.
        let ctx = Context {
            agent: "claude".to_string(),
            now: 1010,
            now_ms: Some(1_010_000),
            ..Context::default()
        };
        let mut payload = serde_json::Map::new();
        let next = hook::step(Some(&done), &payload, Action::Prompt, &ctx).state;
        payload.insert("tool_name".to_string(), "Bash".into());
        payload.insert(
            "tool_input".to_string(),
            serde_json::json!({"command": "cargo test"}),
        );
        let asks = hook::step(Some(&next), &payload, Action::Ask, &ctx).state;
        assert!(asks.asked_command.is_some());
        assert!(!answerable_by_command(&asks));
        let mut alone = asks.clone();
        alone.subagents = 0;
        assert!(answerable_by_command(&alone));
    }

    #[test]
    fn an_answer_is_taken_only_for_the_record_that_was_read() {
        let scratch = Scratch::new("codexanswer");
        let (store, _) = scratch.store();
        let file = store.session_file("codex", "p39-ans");
        let seen = codex_waiting("p39-ans");
        // A hook came in, in the same second, after the sweep read the record: the
        // record is left alone.
        let mut newer = seen.clone();
        newer.rev = 8;
        assert!(store::write_session(&file, &newer).is_ok());
        take_answer(&store, &file, &seen, 1005, &|old| {
            answerable(old, &store.all())
        });
        let kept = store::read_session(&file).unwrap_or_default();
        assert_eq!((kept.status, kept.asks.len()), (Status::Waiting, 1));
        // Another conversation came to the pane meanwhile: the report may be its own.
        assert!(store::write_session(&file, &seen).is_ok());
        let other = store.session_file("codex", "p39-other");
        let mut came = codex_waiting("p39-other");
        came.status = Status::Working;
        came.asks.clear();
        assert!(store::write_session(&other, &came).is_ok());
        take_answer(&store, &file, &seen, 1005, &|old| {
            answerable(old, &store.all())
        });
        assert_eq!(
            store::read_session(&file).unwrap_or_default().status,
            Status::Waiting
        );
        assert!(fs::remove_file(&other).is_ok());
        // The record read: it works again, the request is closed, and the change is in
        // the journal.
        assert!(store::write_session(&file, &seen).is_ok());
        take_answer(&store, &file, &seen, 1005, &|old| {
            answerable(old, &store.all())
        });
        let answered = store::read_session(&file).unwrap_or_default();
        assert_eq!(
            (
                answered.status,
                answered.detail.as_str(),
                answered.asks.len(),
                answered.ask_turns.len(),
                answered.asked_ms,
                answered.updated,
                answered.turn_id.as_str()
            ),
            (Status::Working, "", 0, 0, None, 1005, "t1")
        );
        let journal = fs::read_to_string(store.paths.events()).unwrap_or_default();
        assert!(
            journal.contains("\"from\":\"waiting\"") && journal.contains("\"to\":\"working\""),
            "{journal}"
        );
        // Without the lock nothing is written.
        assert!(store::write_session(&file, &seen).is_ok());
        let held = store.lock();
        take_answer(&store, &file, &seen, 1006, &|old| {
            answerable(old, &store.all())
        });
        drop(held);
        assert_eq!(
            store::read_session(&file).unwrap_or_default().status,
            Status::Waiting
        );
    }

    #[test]
    fn held_turn_ends_when_agents_are_done_and_claude_is_silent() {
        let scratch = Scratch::new("held");
        let (store, settings) = scratch.store();
        let finished = r#"{"agentType":"general-purpose","description":"Survey wiki","requestShape":"background","toolUseId":"toolu_1","finished":true}"#;
        let transcript = claude_session(&scratch, &[("a1", finished, ANSWER)]);
        let now = modified(&transcript).unwrap_or(0) + GRACE_SEC;
        let file = store.session_file("claude", "s1");
        assert!(store::write_session(&file, &held_session(&transcript, now)).is_ok());

        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        let session = store::read_session(&file).unwrap_or_default();
        assert_eq!(session.status, Status::Done);
        assert_eq!((session.done_at, session.awaiting), (Some(now), None));
        assert_eq!(session.place, "zellij:dev#4");
        assert_eq!(session.agents.len(), 1);
    }

    #[test]
    fn held_turn_waits_for_running_agents_and_for_claude() {
        let scratch = Scratch::new("hold");
        let (store, settings) = scratch.store();
        let running =
            r#"{"agentType":"general-purpose","requestShape":"background","toolUseId":"toolu_1"}"#;
        let transcript = claude_session(&scratch, &[("a1", running, TOOL)]);
        let now = modified(&transcript).unwrap_or(0) + GRACE_SEC;
        let file = store.session_file("claude", "s1");
        assert!(store::write_session(&file, &held_session(&transcript, now)).is_ok());
        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        let status = |file: &Path| store::read_session(file).map(|s| s.status);
        assert_eq!(status(&file), Some(Status::Working));

        // The agent has just finished: Claude Code may still go on with the turn by itself.
        let finished = r#"{"agentType":"general-purpose","requestShape":"background","toolUseId":"toolu_1","finished":true}"#;
        claude_session(&scratch, &[("a1", finished, ANSWER)]);
        let just = modified(&transcript).unwrap_or(0) + 5;
        assert!(store::write_session(&file, &held_session(&transcript, just)).is_ok());
        sweep_at(&store, &settings, just, &scratch.0.join("codex"));
        assert_eq!(status(&file), Some(Status::Working));
    }

    /// Sets the modification time of file `path` to `secs`, unix seconds.
    fn stamp(path: &Path, secs: i64) {
        let time = UNIX_EPOCH + std::time::Duration::from_secs(secs.unsigned_abs());
        let file = fs::File::options().write(true).open(path);
        assert!(file.and_then(|file| file.set_modified(time)).is_ok());
    }

    #[test]
    fn held_turn_is_not_ended_while_claude_works_on_it() {
        let scratch = Scratch::new("resumed");
        let (store, settings) = scratch.store();
        let finished = r#"{"agentType":"general-purpose","requestShape":"background","toolUseId":"toolu_1","finished":true}"#;
        let transcript = claude_session(&scratch, &[("a1", finished, ANSWER)]);
        let base = modified(&transcript).unwrap_or(0);
        let file = store.session_file("claude", "s1");
        let status =
            |file: &Path| store::read_session(file).map(|s| (s.status, s.awaiting.is_some()));

        // The agent has finished, Claude Code went on with the turn and started a long
        // command: there are no hooks until it finishes.
        scratch.write(
            "proj/s1.jsonl",
            &format!("{{\"type\":\"user\"}}\n{ANSWER}\n{TOOL}\n"),
        );
        stamp(&transcript, base);
        let now = base + 10 * GRACE_SEC;
        assert!(store::write_session(&file, &held_session(&transcript, now)).is_ok());
        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        assert_eq!(status(&file), Some((Status::Working, true)));

        // Writing the answer: the last record is the end of an answer, but the transcript
        // has just changed.
        scratch.write(
            "proj/s1.jsonl",
            &format!("{{\"type\":\"user\"}}\n{TOOL}\n{ANSWER}\n"),
        );
        stamp(&transcript, now - 5);
        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        assert_eq!(status(&file), Some((Status::Working, true)));

        // The answer is finished, Stop did not come, Claude Code is silent: the sweep ends
        // the turn.
        let later = now - 5 + GRACE_SEC;
        sweep_at(&store, &settings, later, &scratch.0.join("codex"));
        assert_eq!(status(&file), Some((Status::Done, false)));
    }

    #[test]
    fn held_turn_resumed_while_the_sweep_waited_is_kept() {
        let scratch = Scratch::new("race");
        let (store, settings) = scratch.store();
        let finished = r#"{"agentType":"general-purpose","requestShape":"background","toolUseId":"toolu_1","finished":true}"#;
        let transcript = claude_session(&scratch, &[("a1", finished, ANSWER)]);
        let now = modified(&transcript).unwrap_or(0) + GRACE_SEC;
        let file = store.session_file("claude", "s1");
        let seen = held_session(&transcript, now);
        assert!(store::write_session(&file, &seen).is_ok());
        let status = |file: &Path| store::read_session(file).map(|s| s.status);

        // The sweep decided that Claude Code is silent.
        let found = claude_found(&transcript, now, 1800);
        assert!(held_too_long(&seen, &found, now, 1800));
        // While it waited for the lock, Claude Code went on with the turn with its command:
        // there is no hook.
        scratch.write(
            "proj/s1.jsonl",
            &format!("{{\"type\":\"user\"}}\n{ANSWER}\n{TOOL}\n"),
        );
        stamp(&transcript, now);
        let still = |old: &Session| claude_held_too_long(old, now, 1800);
        assert!(!finish(&store, &settings, &file, &seen, now, still));
        assert_eq!(status(&file), Some(Status::Working));

        // The command has finished, the answer is finished, and Claude Code is silent again.
        scratch.write(
            "proj/s1.jsonl",
            &format!("{{\"type\":\"user\"}}\n{TOOL}\n{ANSWER}\n"),
        );
        stamp(&transcript, now - GRACE_SEC);
        assert!(finish(&store, &settings, &file, &seen, now, still));
        assert_eq!(status(&file), Some(Status::Done));
    }

    #[test]
    fn held_turn_waits_for_background_tasks_up_to_the_silence_threshold() {
        let scratch = Scratch::new("tasks");
        let (store, settings) = scratch.store();
        let transcript = claude_session(&scratch, &[]);
        let base = modified(&transcript).unwrap_or(0);
        let file = store.session_file("claude", "s1");
        // The turn waits for a background command: Claude Code is silent, the transcript
        // ends with the end of an answer.
        let mut session = held_session(&transcript, base);
        session.awaiting = Some(base);
        session.updated = base;
        session.held = 1;
        session.bg = 1;
        assert!(store::write_session(&file, &session).is_ok());
        let read = |file: &Path| store::read_session(file).unwrap_or_default();

        sweep_at(
            &store,
            &settings,
            base + 10 * GRACE_SEC,
            &scratch.0.join("codex"),
        );
        assert_eq!(
            read(&file).status,
            Status::Working,
            "команда может идти и дольше"
        );

        // The silence threshold has passed, and Claude Code never went on with the turn:
        // probably a server is in the background. The turn is over, and the notification
        // says how many tasks were left in the background.
        let later = base + 30 * 60;
        sweep_at(&store, &settings, later, &scratch.0.join("codex"));
        let done = read(&file);
        assert_eq!((done.status, done.done_at), (Status::Done, Some(later)));
        assert_eq!((done.awaiting, done.held, done.bg), (None, 0, 1));
    }

    #[test]
    fn agy_hold_lasts_while_a_working_subagent_writes_its_transcript() {
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        let scratch = Scratch::new("agyhold");
        let transcript = |id: &str| {
            scratch
                .0
                .join("brain")
                .join(id)
                .join(".system_generated/logs/transcript_full.jsonl")
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs() as i64);
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        for (id, at) in [("c1", hour_ago), ("k1", SystemTime::now())] {
            let file = transcript(id);
            if let Some(dir) = file.parent() {
                assert!(std::fs::create_dir_all(dir).is_ok());
            }
            assert!(std::fs::write(&file, "{}\n").is_ok());
            let touched = std::fs::File::options()
                .write(true)
                .open(&file)
                .and_then(|opened| opened.set_modified(at));
            assert!(touched.is_ok());
        }
        let mut session = Session {
            agent: antigravity::AGENT.to_string(),
            session_id: "c1".to_string(),
            status: Status::Working,
            awaiting: Some(now - 3600),
            updated: now - 3600,
            transcript: Some(transcript("c1").to_string_lossy().into_owned()),
            agents: vec![SubAgent {
                id: "k1".to_string(),
                running: true,
                ..SubAgent::default()
            }],
            ..Session::default()
        };
        assert!(!agy_held_too_long(&session, now + 10, 1800));
        // A subagent that has ended holds nothing, however fresh its transcript.
        session.agents[0].running = false;
        assert!(agy_held_too_long(&session, now + 10, 1800));
        // Neither does a working one that has been silent as long as the session.
        session.agents[0].running = true;
        assert!(agy_held_too_long(&session, now + 3600, 1800));
        // A turn that is not held is not for the sweep to end.
        session.awaiting = None;
        assert!(!agy_held_too_long(&session, now + 3600, 1800));
    }

    /// This very process as the hook would record it; `None` without /proc.
    fn this_process() -> Option<crate::model::AgentProcess> {
        let stat = fs::read_to_string("/proc/self/stat").ok()?;
        // Field 22, the start time; the fields after the name start with field 3.
        let start = stat[stat.rfind(')')? + 1..]
            .split_whitespace()
            .nth(19)?
            .parse()
            .ok()?;
        Some(crate::model::AgentProcess {
            pid: std::process::id(),
            start,
        })
    }

    /// A working session of agy in pane 7 that holds its turn for background work.
    /// A question on the pane of agy with the question line `text`.
    fn asked(text: &str) -> Option<antigravity::Choice> {
        antigravity::choice(&format!("{text}\n> 1. Yes\n  2. No\n"))
    }

    fn asking_session(scratch: &Scratch) -> (Store, Settings, PathBuf) {
        let (store, settings) = scratch.store();
        let session = Session {
            status: Status::Working,
            place: "zellij:main#7".to_string(),
            awaiting: Some(110),
            held: 1,
            rev: 5,
            ..agy_session("asks", None)
        };
        let file = store.session_file(antigravity::AGENT, "asks");
        assert!(store::write_session(&file, &session).is_ok());
        (store, settings, file)
    }

    #[test]
    fn a_question_on_the_pane_is_waited_on_and_keeps_the_background_work() {
        let scratch = Scratch::new("agyasks");
        let (store, settings, file) = asking_session(&scratch);
        let read = || store::read_session(&file).unwrap_or_default();
        let question = |text: &str| asked(text);
        look(
            &store,
            &settings,
            &file,
            &read(),
            question("Create this file?"),
            200,
        );
        let asked = read();
        assert_eq!(
            (
                asked.status,
                asked.detail.as_str(),
                asked.awaiting,
                asked.held
            ),
            (Status::Waiting, "Create this file?", Some(110), 1)
        );
        // Another question in its place replaces it.
        look(
            &store,
            &settings,
            &file,
            &read(),
            question("Overwrite the file?"),
            201,
        );
        assert_eq!(read().detail, "Overwrite the file?");
        // Gone: one look marks it, a second one in the same second does not count.
        look(&store, &settings, &file, &read(), None, 300);
        look(&store, &settings, &file, &read(), None, 300);
        assert_eq!((read().status, read().unseen), (Status::Waiting, Some(300)));
        // Seen again: the mark goes.
        look(
            &store,
            &settings,
            &file,
            &read(),
            question("Overwrite the file?"),
            301,
        );
        assert_eq!((read().status, read().unseen), (Status::Waiting, None));
        look(&store, &settings, &file, &read(), None, 302);
        look(&store, &settings, &file, &read(), None, 303);
        let answered = read();
        assert_eq!(
            (
                answered.status,
                answered.detail.as_str(),
                answered.awaiting,
                answered.held,
                answered.unseen
            ),
            (Status::Working, "", Some(110), 1, None)
        );
    }

    #[test]
    fn a_question_about_another_file_in_the_same_words_is_taken() {
        let scratch = Scratch::new("agykey");
        let (store, settings, file) = asking_session(&scratch);
        let read = || store::read_session(&file).unwrap_or_default();
        let screen = |path: &str| {
            antigravity::choice(&format!(
                "Create file\n──────────\n{path}\nAllow creation of this file?\n> 1. Yes\n  2. No\n"
            ))
        };
        look(
            &store,
            &settings,
            &file,
            &read(),
            screen("docs/review.md"),
            100,
        );
        let first = read();
        assert_eq!(first.status, Status::Waiting);
        look(
            &store,
            &settings,
            &file,
            &first,
            screen("config/release.toml"),
            101,
        );
        let second = read();
        assert_eq!(second.detail, first.detail);
        assert_ne!(second.question_key, first.question_key);
        assert_eq!(second.rev, first.rev + 1);
    }

    #[test]
    fn a_pane_taken_by_another_conversation_while_read_is_left_alone() {
        let scratch = Scratch::new("agyrival");
        let (store, settings, file) = asking_session(&scratch);
        let seen = store::read_session(&file).unwrap_or_default();
        // While the pane was read, another conversation started in it.
        let newcomer = Session {
            status: Status::Working,
            place: seen.place.clone(),
            ..agy_session("newcomer", None)
        };
        let other = store.session_file(antigravity::AGENT, "newcomer");
        assert!(store::write_session(&other, &newcomer).is_ok());
        look(
            &store,
            &settings,
            &file,
            &seen,
            asked("Delete the cache?"),
            100,
        );
        let kept = store::read_session(&file).unwrap_or_default();
        assert_eq!((kept.status, kept.rev), (Status::Working, seen.rev));
    }

    #[test]
    fn a_held_turn_is_not_ended_without_the_lock() {
        let scratch = Scratch::new("agynolock");
        let (store, settings, file) = asking_session(&scratch);
        let seen = store::read_session(&file).unwrap_or_default();
        let held = store.lock();
        assert!(!finish(&store, &settings, &file, &seen, 10_000, |_| true));
        assert_eq!(
            store::read_session(&file).map(|session| session.status),
            Some(Status::Working)
        );
        drop(held);
        assert!(finish(&store, &settings, &file, &seen, 10_000, |_| true));
    }

    #[test]
    fn a_pane_unread_in_time_is_not_silence() {
        let scratch = Scratch::new("agylate");
        let (store, settings, file) = asking_session(&scratch);
        let seen = store::read_session(&file).unwrap_or_default();
        let late = Err(Unanswered::Late);
        let failed = Err(Unanswered::Failed);
        let calm = Ok("Running the tests\n".to_string());
        let asks = Ok("Create?\n> 1. Yes\n  2. No\n".to_string());
        assert!(!agy_asks(&store, &settings, &file, &seen, Some(&late), 100));
        assert!(agy_asks(
            &store,
            &settings,
            &file,
            &seen,
            Some(&failed),
            100
        ));
        assert!(agy_asks(&store, &settings, &file, &seen, None, 100));
        assert!(agy_asks(&store, &settings, &file, &seen, Some(&calm), 100));
        assert_eq!(store::read_session(&file).unwrap_or_default().rev, seen.rev);
        assert!(!agy_asks(&store, &settings, &file, &seen, Some(&asks), 100));
        assert_eq!(
            store::read_session(&file).unwrap_or_default().status,
            Status::Waiting
        );
    }

    #[test]
    fn approval_answers_only_the_question_that_was_shown() {
        let waiting = Session {
            status: Status::Waiting,
            place: "zellij:main#7".to_string(),
            detail: "Allow creation of this file?".to_string(),
            question_key: "review".to_string(),
            question_no: 3,
            started: 31000,
            ..agy_session("shown", None)
        };
        assert_eq!(waiting.shown_question(), "31000.3#review");
        assert_eq!(agy_record_shows(&waiting, "31000.3#review"), Ok(()));
        // Another process saw another question after the row was drawn.
        let changed = agy_record_shows(&waiting, "31000.3#release");
        assert!(changed.is_err_and(|text| text.contains("Allow creation of this file?")));
        // The same question was answered and asked anew since: another request.
        let anew = agy_record_shows(&waiting, "31000.2#review");
        assert!(anew.is_err_and(|text| text.contains("Allow creation of this file?")));
        // The record was removed and made anew since: its first question is another.
        let remade = agy_record_shows(&waiting, "30990.3#review");
        assert!(remade.is_err_and(|text| text.contains("Allow creation of this file?")));
        // The row showed no question, the record has one by now.
        let unseen = agy_record_shows(&waiting, "");
        assert!(unseen.is_err_and(|text| text.contains("Allow creation of this file?")));
        // A session that is not at work has no question, whatever its pane shows.
        let resting_text = tr!(
            "the agy session is not at work: a menu on its pane is not its question",
            "сессия agy не работает: меню в её панели — не её вопрос",
            "сесія agy не працює: меню в її панелі — не її питання"
        );
        for status in [Status::Idle, Status::Done] {
            let resting = Session {
                status,
                question_key: String::new(),
                ..waiting.clone()
            };
            assert_eq!(
                agy_record_shows(&resting, "").err(),
                Some(resting_text.clone()),
                "{status:?}"
            );
        }
    }

    #[test]
    fn no_enter_goes_without_the_lock() {
        let scratch = Scratch::new("agyyesbusy");
        let (store, _settings, file) = asking_session(&scratch);
        // Not in zellij: were the lock not needed, the answer would be refused for that.
        let mut session = store::read_session(&file).unwrap_or_default();
        session.place = "tmux:0.1".to_string();
        assert!(store::write_session(&file, &session).is_ok());
        let held = store.try_lock();
        assert!(held.is_some());
        let busy = panes::approve_in(&store, &file, &session.shown_question());
        assert_eq!(
            busy.err(),
            Some(tr!(
                "the list is busy: try again in a moment",
                "список занят: попробуй через мгновение",
                "список зайнятий: спробуй за мить"
            ))
        );
        drop(held);
        let free = panes::approve_in(&store, &file, &session.shown_question());
        assert!(free.is_err_and(|text| text.contains("tmux:0.1")));
    }

    #[test]
    fn a_turn_removed_from_the_list_meanwhile_stays_removed() {
        let scratch = Scratch::new("agyfinish");
        let (store, settings, file) = asking_session(&scratch);
        let seen = store::read_session(&file).unwrap_or_default();
        let mut removed = seen.clone();
        removed.accepted = true;
        assert!(store::write_session(&file, &removed).is_ok());
        assert!(!finish(&store, &settings, &file, &seen, 10_000, |_| true));
        let kept = store::read_session(&file).unwrap_or_default();
        assert_eq!((kept.status, kept.accepted), (Status::Working, true));
        // A hook in the same second as the sweep's look: only the revision tells.
        let mut moved = seen.clone();
        moved.rev += 1;
        assert!(store::write_session(&file, &moved).is_ok());
        assert!(!finish(&store, &settings, &file, &seen, 10_000, |_| true));
        assert!(finish(&store, &settings, &file, &moved, 10_000, |_| true));
        assert_eq!(
            store::read_session(&file).unwrap_or_default().status,
            Status::Done
        );
    }

    #[test]
    fn a_look_overtaken_by_another_change_is_dropped() {
        let scratch = Scratch::new("agystale");
        let (store, settings, file) = asking_session(&scratch);
        let read = || store::read_session(&file).unwrap_or_default();
        // A hook event in the same second after the pane was read: only the revision
        // tells.
        let seen = read();
        let mut moved = seen.clone();
        moved.rev += 1;
        assert!(store::write_session(&file, &moved).is_ok());
        look(&store, &settings, &file, &seen, asked("Create?"), 100);
        assert_eq!(read().status, Status::Working);
        // The session was accepted after the pane was read.
        let seen = read();
        let mut accepted = seen.clone();
        accepted.accepted = true;
        assert!(store::write_session(&file, &accepted).is_ok());
        look(&store, &settings, &file, &seen, asked("Create?"), 100);
        assert_eq!((read().status, read().accepted), (Status::Working, true));
        // The lock is busy: nothing is written without it.
        accepted.accepted = false;
        assert!(store::write_session(&file, &accepted).is_ok());
        let held = store.lock();
        look(&store, &settings, &file, &read(), asked("Create?"), 100);
        assert_eq!(read().status, Status::Working);
        drop(held);
        look(&store, &settings, &file, &read(), asked("Create?"), 100);
        assert_eq!(read().status, Status::Waiting);
    }

    #[test]
    fn a_pane_shows_the_only_session_that_may_be_in_front() {
        let pane = |sid: &str, place: &str| Session {
            status: Status::Working,
            place: place.to_string(),
            ..agy_session(sid, None)
        };
        let one = pane("one", "zellij:main#7");
        let all = |sessions: Vec<Session>| -> Vec<(PathBuf, Session)> {
            sessions
                .into_iter()
                .map(|session| (PathBuf::new(), session))
                .collect()
        };
        assert!(in_front(&one, &all(vec![one.clone()])));
        // Another open session in the same pane, without a process to tell: ambiguous.
        let other = pane("other", "zellij:main#7");
        assert!(!in_front(&one, &all(vec![one.clone(), other.clone()])));
        assert!(!in_front(&other, &all(vec![one.clone(), other.clone()])));
        // A closed one, or one in another pane, does not count.
        let closed = Session {
            ended: true,
            ..other.clone()
        };
        let elsewhere = pane("elsewhere", "zellij:main#8");
        assert!(in_front(&one, &all(vec![one.clone(), closed, elsewhere])));
        // Two processes, each in the foreground of a terminal of its own inside the same
        // pane, as in two windows of a terminal multiplexer: neither is known to be in
        // front. One that is not in the foreground leaves the pane to the other.
        let process = |pid: u32| crate::model::AgentProcess { pid, start: 1 };
        let first = Session {
            process: Some(process(11)),
            ..one.clone()
        };
        let second = Session {
            process: Some(process(12)),
            ..other.clone()
        };
        let both = all(vec![first.clone(), second.clone()]);
        let foreground = |_: crate::model::AgentProcess| Some(true);
        assert!(!in_front_by(&first, &both, &foreground));
        assert!(!in_front_by(&second, &both, &foreground));
        let only_second = |process: crate::model::AgentProcess| Some(process.pid == 12);
        assert!(!in_front_by(&first, &both, &only_second));
        assert!(in_front_by(&second, &both, &only_second));
        // One whose process is gone does not count, and is not in front itself.
        let Some(alive) = this_process() else {
            return;
        };
        let gone = Session {
            process: Some(crate::model::AgentProcess { start: 0, ..alive }),
            ..other
        };
        assert!(in_front(&one, &all(vec![one.clone(), gone.clone()])));
        assert!(!in_front(&gone, &all(vec![one, gone.clone()])));
    }

    fn agy_session(sid: &str, process: Option<crate::model::AgentProcess>) -> Session {
        Session {
            agent: antigravity::AGENT.to_string(),
            session_id: sid.to_string(),
            status: Status::Done,
            updated: 100,
            process,
            ..Session::default()
        }
    }

    #[test]
    fn agy_sessions_close_once_their_agy_is_gone() {
        let Some(alive) = this_process() else {
            return;
        };
        // The same pid with a start time it does not have: a process that is gone.
        let gone = crate::model::AgentProcess { start: 0, ..alive };
        let scratch = Scratch::new("agyclose");
        let (store, _) = scratch.store();
        let mut accepted = agy_session("accepted", Some(gone));
        accepted.accepted = true;
        for session in [
            agy_session("alive", Some(alive)),
            agy_session("gone", Some(gone)),
            accepted,
        ] {
            let file = store.session_file(antigravity::AGENT, &session.session_id);
            assert!(store::write_session(&file, &session).is_ok());
        }
        close_exited_at(&store, 200);
        let read = |sid: &str| {
            store::read_session(&store.session_file(antigravity::AGENT, sid)).unwrap_or_default()
        };
        assert!(!read("alive").ended);
        let closed = read("gone");
        assert_eq!(
            (closed.ended, closed.status, closed.process),
            (true, Status::Done, Some(gone))
        );
        let closed = read("accepted");
        assert_eq!((closed.ended, closed.accepted), (true, true));
    }

    #[test]
    fn agy_hold_ended_by_the_sweep_keeps_the_process() {
        let Some(alive) = this_process() else {
            return;
        };
        let scratch = Scratch::new("agykeep");
        let (store, settings) = scratch.store();
        let mut session = agy_session("held", Some(alive));
        session.status = Status::Working;
        session.awaiting = Some(100);
        let file = store.session_file(antigravity::AGENT, "held");
        assert!(store::write_session(&file, &session).is_ok());
        sweep_at(&store, &settings, 100 + 1800, &scratch.0.join("codex"));
        let done = store::read_session(&file).unwrap_or_default();
        assert_eq!(
            (done.status, done.ended, done.process),
            (Status::Done, false, Some(alive))
        );
    }

    #[test]
    fn sweep_updates_open_sessions_only() {
        let scratch = Scratch::new("sweep");
        let (store, settings) = scratch.store();
        let transcript = claude_session(&scratch, &MIXED);
        let now = modified(&transcript).unwrap_or(0);
        let session = |sid: &str, ended: bool| Session {
            agent: "claude".to_string(),
            session_id: sid.to_string(),
            status: Status::Working,
            started: now - 60,
            turn_started: Some(now - 60),
            ended,
            transcript: Some(transcript.to_string_lossy().into_owned()),
            ..Session::default()
        };
        for (sid, ended) in [("open", false), ("closed", true)] {
            let file = store.session_file("claude", sid);
            assert!(store::write_session(&file, &session(sid, ended)).is_ok());
        }
        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        let read = |sid: &str| store::read_session(&store.session_file("claude", sid));
        assert_eq!(read("open").map(|s| s.agents.len()), Some(4));
        assert_eq!(read("closed").map(|s| s.agents.len()), Some(0));
    }
}
