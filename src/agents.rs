//! Агенты, которых запускает сессия: субагенты Claude Code и дочерние агенты Codex.
//!
//! Claude Code кладёт рядом с транскриптом сессии каталог `<сессия>/subagents/`. В нём на
//! каждого агента `agent-<id>.meta.json` (тип, описание, фоновый ли, а по окончании —
//! `"finished": true`) и транскрипт агента `agent-<id>.jsonl`. Codex пишет журнал
//! дочернего агента как журнал отдельной сессии со ссылкой на родительскую
//! (`observe::codex_children`).
//!
//! Сверка (`observe::sync`) раз в несколько секунд обновляет у открытых сессий список
//! агентов: те, что работали в текущем ходе, и те, что ещё работают. Хук на конце хода
//! Claude Code смотрит, не ждёт ли тот своих фоновых агентов (`waiting_for`) или других
//! фоновых задач (`Session::held`): тогда ход не окончен. Когда они закончат, Claude Code
//! сам продолжит ход; если же он молчит, а его транскрипт кончается концом ответа, ход
//! завершает сверка (`finish`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::antigravity;
use crate::config::{self, Paths, Settings, env_nonempty};
use crate::hook::{self, Action, Context};
use crate::model::{Session, Status, SubAgent};
use crate::notify;
use crate::observe;
use crate::panes;
use crate::procs;
use crate::store::{self, Store};
use crate::tr;

/// Сколько законченных агентов одной сессии помнить: у ревью кода их бывает несколько
/// десятков. Работающие помнятся все.
const KEEP: usize = 20;
/// Сколько секунд после конца последнего фонового агента ждать, что Claude Code сам
/// продолжит ход, прежде чем завершить его сверкой.
const GRACE_SEC: i64 = 60;
/// Сколько байт с конца транскрипта агента просматривать в поисках его последней записи.
const LOG_TAIL: u64 = 64 * 1024;
/// То же для транскрипта самой сессии: после конца ответа Claude Code дописывает в него
/// служебные записи на десятки килобайт.
const TRANSCRIPT_TAIL: u64 = 512 * 1024;

/// Обновляет списки агентов у открытых сессий на этой машине.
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
    let mut reads = PaneReads::new();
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
    for (file, session) in open {
        if session.agent == antigravity::AGENT {
            // A question on the pane is looked for first: a turn that asks is not silent.
            let quiet = agy_asks(store, settings, &file, &session, &all, &mut reads, now);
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
        let _lock = store.lock();
        // Под блокировкой перечитываем: сессию мог только что обновить хук.
        if let Some(mut fresh) = store::read_session(&file).filter(tracked) {
            fresh.agents = agents;
            // Не удалось записать — попробуем на следующей сверке.
            let _ = store::write_session(&file, &fresh);
        }
    }
}

/// Агент, каким его видно по файлам, и ставит ли ему Claude Code отметку об окончании.
#[derive(Clone, Debug)]
struct Found {
    agent: SubAgent,
    marked: bool,
}

/// Ход ждал фоновой работы, она кончилась, а Claude Code уже `GRACE_SEC` молчит и сам
/// ход не продолжил.
///
/// Что кончились агенты, видно по их файлам. Другие фоновые задачи (`Session::held`) —
/// команды, мониторы, воркфлоу — отметок не оставляют: пока Claude Code не продолжил ход,
/// они считаются идущими. Ход, который ждёт их дольше порога молчания `stale`, ждёт того,
/// что само не кончится, — например, запущенного в фоне сервера: он окончен.
///
/// Хуков, по которым видно, что Claude Code продолжил ход, может не быть долго: о начале
/// своего инструмента он не сообщает, а о конце сообщит, только когда, например, тесты
/// доработают. Поэтому молчание проверяется и по транскрипту сессии: он не менялся
/// `GRACE_SEC`, и последняя запись разговора в нём — конец ответа, а не вызов
/// инструмента или начатый ответ.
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

/// How long one sweep may spend reading panes. zellij can hang, and a sweep must not
/// wait for it once per pane: whatever commands and panels trigger the sweep wait too.
const READ_BUDGET: Duration = Duration::from_secs(2);

/// The panes one sweep reads, within `READ_BUDGET`. A zellij session that failed to
/// answer once is not asked again in the same sweep.
struct PaneReads {
    until: Instant,
    failed: HashSet<String>,
}

impl PaneReads {
    fn new() -> Self {
        PaneReads {
            until: Instant::now() + READ_BUDGET,
            failed: HashSet::new(),
        }
    }

    /// The screen of the pane at `place`; `None` when it could not be read or this sweep
    /// has no time left for it.
    fn screen(&mut self, place: &str) -> Option<String> {
        let (zellij, _) = panes::target(place)?;
        if Instant::now() >= self.until || self.failed.contains(zellij) {
            return None;
        }
        let screen = panes::screen(place);
        if screen.is_none() {
            self.failed.insert(zellij.to_string());
        }
        screen
    }
}

/// Whether the pane of the agy session `session` shows that session now, so that a
/// question on it is the session's own.
///
/// A recorded process tells it on Linux: it must run in the foreground of its terminal,
/// neither stopped (Ctrl+Z) nor in the background. Where that cannot be told — no
/// `/proc`, no terminal, no process recorded — the session must be the only open one in
/// its pane that may be in front. A pane with two such sessions is ambiguous, and
/// neither of them is taken to be asked.
pub fn in_front(session: &Session, all: &[(PathBuf, Session)]) -> bool {
    if let Some(front) = session.process.and_then(procs::in_front) {
        return front;
    }
    if session.process.is_some_and(procs::gone) {
        return false;
    }
    !all.iter().any(|(_, other)| {
        (other.agent != session.agent || other.session_id != session.session_id)
            && !other.ended
            && other.place == session.place
            && other.process.and_then(procs::in_front) != Some(false)
    })
}

/// Reads the pane of a working or waiting session of agy, which tells its hooks nothing
/// of a question it asks: a permission prompt, a choice between ways to go on. The screen
/// is the only sign of it (`antigravity::choice`). Returns whether the turn may be ended
/// for silence: not while a question is on the pane. A pane that cannot be read does not
/// keep the turn, or a turn outside a live zellij would never end.
///
/// - A working session whose pane shows a question waits for you (`Action::Asked`), with
///   the notification of a permission request. Another question in place of the one
///   shown replaces it, with a notification of its own.
/// - A waiting session whose pane shows no question got its answer and works again
///   (`Action::Answered`), but only on the second such look in a later second
///   (`Session::unseen`): one look could catch the pane while agy redraws it.
/// - A session that is idle or done is not looked at: a menu then is one you opened.
///   Nor is a session that its pane does not show now ([`in_front`]).
///
/// The change is made only under the lock, and only to the record the pane was read
/// for: still open and not accepted, with the same revision (`Session::rev`). A hook
/// that came in meanwhile knows better than the screen. When the lock is busy, the next
/// sweep looks again.
fn agy_asks(
    store: &Store,
    settings: &Settings,
    file: &Path,
    seen: &Session,
    all: &[(PathBuf, Session)],
    reads: &mut PaneReads,
    now: i64,
) -> bool {
    if !matches!(seen.status, Status::Working | Status::Waiting)
        || panes::target(&seen.place).is_none()
        || !in_front(seen, all)
    {
        return true;
    }
    let Some(screen) = reads.screen(&seen.place) else {
        return true;
    };
    let detail = antigravity::choice(&screen).map(|choice| choice.detail());
    let quiet = detail.is_none();
    look(store, settings, file, seen, detail, now);
    quiet
}

/// Applies a look at the pane of the agy session `seen` (see [`agy_asks`]): `detail` is
/// what the question on it gives the session to show, `None` without a question.
fn look(
    store: &Store,
    settings: &Settings,
    file: &Path,
    seen: &Session,
    detail: Option<String>,
    now: i64,
) {
    // A step of the session, or a new mark of a look without the question.
    let change = match (&detail, seen.status, seen.unseen) {
        (Some(_), Status::Working, _) => Ok(Action::Asked),
        (Some(detail), Status::Waiting, _) if *detail != seen.detail => Ok(Action::Asked),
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
        || old.unseen != seen.unseen
    {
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
    if let Some(detail) = detail {
        payload.insert("question".to_string(), detail.into());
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

/// Checks, right before Enter goes to the pane of an agy session, that the pane shows
/// this session and a question of it now, and that this is the question the session
/// shows, if it shows one. The record alone is not enough: since the last sweep the
/// question may have been answered, and Enter would send whatever is typed in the
/// prompt, or replaced by another one; a working record may not show its question yet.
/// A pane that cannot be read is left alone.
pub fn agy_question(session: &Session) -> Result<antigravity::Choice, String> {
    let place = &session.place;
    let all = Store::new(Paths::from_env()).all();
    if !in_front(session, &all) {
        return Err(tr!(
            "pane {place} does not show this agy session now",
            "панель {place} сейчас показывает не эту сессию agy",
            "панель {place} зараз показує не цю сесію agy"
        ));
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
    if session.status == Status::Waiting && !session.detail.is_empty() && detail != session.detail {
        return Err(tr!(
            "the question has changed: {detail}",
            "вопрос сменился: {detail}",
            "питання змінилося: {detail}"
        ));
    }
    Ok(choice)
}

/// Ends a turn that waited for background work as a `Stop` of the agent would: the
/// status "done" and the notification about the end of the turn. Returns whether the
/// turn was ended.
///
/// While the sweep waited for the lock, the agent may have gone on. Claude Code writes
/// the start of its own tool only to the transcript, with no hook, so the record of the
/// session is not enough: under the lock everything the decision rested on is checked
/// again (`still`, on fresh files), and the session must be untouched since the sweep
/// saw it.
fn finish(
    store: &Store,
    settings: &Settings,
    file: &Path,
    seen: &Session,
    now: i64,
    still: impl Fn(&Session) -> bool,
) -> bool {
    let lock = store.lock();
    let Some(old) = store::read_session(file) else {
        return false;
    };
    if old.updated != seen.updated || !still(&old) {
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
    // Задачи, которых ход так и не дождался, ещё идут: уведомление скажет, сколько их.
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
    /// Держит ли агент ход родителя: фоновый, работает, и Claude Code ставит ему отметку
    /// об окончании. Остальным (агентам воркфлоу, старым версиям) отметку не ставят, и
    /// их «работает» — только догадка по свежести журнала: ход по ней не держим.
    fn holds(&self) -> bool {
        self.marked && self.agent.background && self.agent.running
    }
}

/// Сессия, за агентами которой следим: открытая и не в контейнере.
fn tracked(session: &Session) -> bool {
    !session.ended && !session.accepted && session.container.is_none()
}

/// Начало текущего хода сессии, а без него — начало самой сессии.
fn turn_start(session: &Session) -> i64 {
    session.turn_started.unwrap_or(session.started)
}

/// Агенты для показа: работающие и те, что работали с начала хода `turn`, по времени
/// запуска. Работающие остаются все: по ним видно, что работа идёт. Законченных — не
/// больше, чем помещается до `KEEP`, раньше уходят старые.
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

/// Сколько фоновых агентов Claude Code держат ход сессии с транскриптом `transcript`
/// (см. `Found::holds`). Пока они работают, ход не окончен: когда они закончат, Claude
/// Code продолжит его сам.
pub fn waiting_for(transcript: &str, now: i64, stale: i64) -> usize {
    if transcript.is_empty() {
        return 0;
    }
    claude_found(Path::new(transcript), now, stale)
        .iter()
        .filter(|found| found.holds())
        .count()
}

/// Субагенты сессии Claude Code с транскриптом `transcript`.
pub fn claude(transcript: &Path, now: i64, stale: i64) -> Vec<SubAgent> {
    claude_found(transcript, now, stale)
        .into_iter()
        .map(|found| found.agent)
        .collect()
}

/// Субагенты сессии Claude Code. Агент без отметки об окончании считается работающим,
/// пока его последняя запись — не конец ответа и транскрипт менялся не дольше `stale`
/// секунд назад: так агенты, которым отметку не ставят, и упавший Claude Code не
/// оставляют вечно работающих агентов.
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

/// Субагент Claude Code по его файлам в каталоге `dir`.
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
    // Отметку об окончании Claude Code ставит агентам, запущенным инструментом Agent:
    // у них в meta.json есть `toolUseId`.
    let marked = meta.get("toolUseId").is_some_and(Value::is_string);
    Some(Found { agent, marked })
}

/// Закончен ли ответ: последняя запись разговора в последних `tail` байтах транскрипта
/// `log` — ответ модели с `stop_reason: end_turn`, после которого ничего не пришло.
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

/// Каталог Codex: `$CODEX_HOME` или `~/.codex`.
fn codex_home() -> PathBuf {
    env_nonempty("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env_nonempty("HOME").unwrap_or_default()).join(".codex"))
}

/// Время изменения файла, unix-секунды.
pub(crate) fn modified(path: &Path) -> Option<i64> {
    unix(fs::metadata(path).ok()?.modified().ok()?)
}

/// Время создания файла, unix-секунды, если файловая система его хранит.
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

    /// Каталог с файлами во временном каталоге системы.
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

        /// Хранилище в этом каталоге; уведомления не отправляются.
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

    /// Транскрипт сессии `s1`, которая закончила ответ, и её субагенты: `(id, meta.json,
    /// последняя запись журнала)`.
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

    /// Фоновый агент инструмента Agent работает; обычный закончил; агент воркфлоу без
    /// отметок работает, а такой же, уже ответивший, — нет.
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
        // Ход держит только агент, которому Claude Code поставит отметку об окончании.
        let path = transcript.to_string_lossy();
        assert_eq!(waiting_for(&path, now, 1800), 1);
        // Давно молчащий агент уже не работает.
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

        // Работающий агент среди двадцати законченных, запущенных в ту же секунду.
        let mut crowd: Vec<SubAgent> = (1..=20)
            .map(|n| agent(&format!("{n:03}-done"), false, 100, 150))
            .collect();
        crowd.push(agent("000-running", true, 100, 150));
        let kept = keep(crowd, 0);
        assert_eq!(kept.len(), KEEP);
        assert!(kept.iter().any(|a| a.id == "000-running"));
        assert_eq!(kept.iter().filter(|a| !a.running).count(), KEEP - 1);

        // Работающих больше лимита — остаются все.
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

        // Агент закончил только что: Claude Code ещё может продолжить ход сам.
        let finished = r#"{"agentType":"general-purpose","requestShape":"background","toolUseId":"toolu_1","finished":true}"#;
        claude_session(&scratch, &[("a1", finished, ANSWER)]);
        let just = modified(&transcript).unwrap_or(0) + 5;
        assert!(store::write_session(&file, &held_session(&transcript, just)).is_ok());
        sweep_at(&store, &settings, just, &scratch.0.join("codex"));
        assert_eq!(status(&file), Some(Status::Working));
    }

    /// Ставит файлу `path` время изменения `secs`, unix-секунды.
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

        // Агент закончил, Claude Code продолжил ход и запустил долгую команду: хуков нет,
        // пока она не доработает.
        scratch.write(
            "proj/s1.jsonl",
            &format!("{{\"type\":\"user\"}}\n{ANSWER}\n{TOOL}\n"),
        );
        stamp(&transcript, base);
        let now = base + 10 * GRACE_SEC;
        assert!(store::write_session(&file, &held_session(&transcript, now)).is_ok());
        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        assert_eq!(status(&file), Some((Status::Working, true)));

        // Пишет ответ: последняя запись — конец ответа, но транскрипт только что менялся.
        scratch.write(
            "proj/s1.jsonl",
            &format!("{{\"type\":\"user\"}}\n{TOOL}\n{ANSWER}\n"),
        );
        stamp(&transcript, now - 5);
        sweep_at(&store, &settings, now, &scratch.0.join("codex"));
        assert_eq!(status(&file), Some((Status::Working, true)));

        // Ответ закончен, Stop не пришёл, Claude Code молчит: ход завершает сверка.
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

        // Сверка решила, что Claude Code молчит.
        let found = claude_found(&transcript, now, 1800);
        assert!(held_too_long(&seen, &found, now, 1800));
        // Пока она ждала блокировку, он продолжил ход своей командой: хука нет.
        scratch.write(
            "proj/s1.jsonl",
            &format!("{{\"type\":\"user\"}}\n{ANSWER}\n{TOOL}\n"),
        );
        stamp(&transcript, now);
        let still = |old: &Session| claude_held_too_long(old, now, 1800);
        assert!(!finish(&store, &settings, &file, &seen, now, still));
        assert_eq!(status(&file), Some(Status::Working));

        // Команда доработала, ответ закончен, и Claude Code снова молчит.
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
        // Ход ждёт фоновую команду: Claude Code молчит, транскрипт кончается концом ответа.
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

        // Порог молчания прошёл, а Claude Code ход так и не продолжил: в фоне, видимо,
        // сервер. Ход окончен, в уведомлении — сколько задач осталось в фоне.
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
        let question = |text: &str| Some(text.to_string());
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
        look(
            &store,
            &settings,
            &file,
            &seen,
            Some("Create?".to_string()),
            100,
        );
        assert_eq!(read().status, Status::Working);
        // The session was accepted after the pane was read.
        let seen = read();
        let mut accepted = seen.clone();
        accepted.accepted = true;
        assert!(store::write_session(&file, &accepted).is_ok());
        look(
            &store,
            &settings,
            &file,
            &seen,
            Some("Create?".to_string()),
            100,
        );
        assert_eq!((read().status, read().accepted), (Status::Working, true));
        // The lock is busy: nothing is written without it.
        accepted.accepted = false;
        assert!(store::write_session(&file, &accepted).is_ok());
        let held = store.lock();
        look(
            &store,
            &settings,
            &file,
            &read(),
            Some("Create?".to_string()),
            100,
        );
        assert_eq!(read().status, Status::Working);
        drop(held);
        look(
            &store,
            &settings,
            &file,
            &read(),
            Some("Create?".to_string()),
            100,
        );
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
