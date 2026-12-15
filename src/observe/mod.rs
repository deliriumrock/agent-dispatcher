//! Agents in containers: they are seen without hooks and without setting up the containers
//! themselves.
//!
//! Hooks report a session from inside the agent. A container usually has none, and if it
//! does, they write to the state directory of the container. The observer looks into the
//! container from outside and learns from the files of the agent what it is doing:
//!
//! - Claude Code keeps `~/.claude/sessions/<pid>.json` for each process: the session ID,
//!   the directory and `status`: `busy`, `waiting` (the reason is in `waitingFor`) or `idle`;
//! - Codex writes the rollout of the session, `~/.codex/sessions/…/rollout-*.jsonl`: a turn
//!   started (`task_started`) and ended (`task_complete`). Permission requests do not get
//!   into the rollout, so a Codex that waits for permission looks like it is working.
//!
//! There are two ways to look into a container. On Linux the container shares the kernel
//! with the host: its processes are seen in `/proc`, and its files through
//! `/proc/<pid>/root`, if the agent runs as the same user (dev containers do just that). A
//! container is recognised by the cgroup of its engine (Docker, Podman, containerd, CRI-O),
//! so agents in sandboxes such as snap and flatpak, which have hooks of their own, do not
//! get here. Where it cannot be seen this way (on macOS, where containers live in a virtual
//! machine, or in a container under another user), the engine itself looks: `docker exec`
//! (or `podman exec`), see `exec`.
//!
//! The changes it notices become the same events the hooks send (`hook::step`):
//! notifications, the journal of status changes and acceptance work as usual.

mod exec;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::DateTime;
use serde_json::{Map, Value};

use crate::config::{self, Settings};
use crate::detect;
use crate::error::Result;
use crate::hook::{self, Action, Context};
use crate::model::{Session, Status, SubAgent};
use crate::notify;
use crate::procs::Procs;
use crate::store::{self, Store};
use crate::text::oneline;
use crate::tr;

/// How often to look into the containers through `/proc` from one process.
const EVERY: Duration = Duration::from_secs(2);
/// How often to look with the command of the engine: each look runs `docker exec`.
const EXEC_EVERY: Duration = Duration::from_secs(5);
/// Every how many seconds to update the time of a session that is still working: otherwise,
/// after `DISP_STALE_MIN` minutes without events, it would count as silent.
const TOUCH_SEC: i64 = 60;
/// How many bytes from the end of the log to read in search of the prompt, the answer and a
/// change of turn.
const TAIL_BYTES: u64 = 2 * 1024 * 1024;
/// How many bytes from the end of the list of Codex sessions to read in search of the title.
const INDEX_BYTES: u64 = 256 * 1024;
/// The events of a Codex rollout that mark the boundaries of a turn.
const TURN_EVENTS: [&str; 3] = ["task_started", "task_complete", "turn_aborted"];
/// The cgroup prefixes a container is recognised by: Docker, Podman, containerd, CRI-O.
const ENGINES: [&str; 4] = ["docker-", "libpod-", "cri-containerd-", "crio-"];

/// What an agent seen in a container is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// A turn goes on.
    Busy,
    /// Waits for a person; the reason in the words of the agent (`permission prompt`,
    /// `input needed`).
    Waiting(String),
    /// No turn: it is over or has not started yet.
    Idle,
}

/// What the agent writes about the session; the paths are inside the container.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Log {
    /// The transcript of Claude Code.
    Claude { transcript: String },
    /// The rollout of the Codex session and the list of the titles of its sessions.
    Codex { rollout: String, index: String },
}

/// How to get to the files of the container.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Access {
    /// Directly: the root of the file system of the container, as the host sees it
    /// (`/proc/<pid>/root`).
    Root(PathBuf),
    /// With the command of the engine: the program `docker` or `podman`.
    Exec(PathBuf),
}

/// A session of an agent in a container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The agent: `claude` or `codex`.
    pub agent: &'static str,
    /// The ID of the session.
    pub sid: String,
    /// The directory of the session inside the container.
    pub cwd: String,
    /// The container: the first 12 characters of its ID, as in `docker ps`.
    pub container: String,
    /// What the agent is doing.
    pub state: State,
    /// When the agent last wrote the log of the session, in unix seconds. For Codex only
    /// this tells that the turn still goes on: the rollout is not tied to a process. `None`:
    /// a checked process stands behind the session (Claude Code).
    pub activity: Option<i64>,
    access: Access,
    log: Log,
}

/// The prompt, the answer, the title of the session and the task: they are read only when
/// something changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Details {
    prompt: Option<String>,
    reply: Option<String>,
    title: Option<String>,
    /// The task and the git branch by the directory of the session.
    project: Option<(String, String)>,
}

/// What one look into the containers saw.
#[derive(Clone, Debug, Default)]
pub struct Look {
    /// The sessions seen.
    pub seen: Vec<Seen>,
    /// The look went into all containers except `blind`; otherwise only into `inspected`.
    pub everywhere: bool,
    /// The containers with agents that could not be looked into.
    pub blind: HashSet<String>,
    /// The containers looked into with the command of the engine.
    pub inspected: HashSet<String>,
}

impl Look {
    /// Whether everything is known about the container. Then a session of it that is not
    /// among those seen has ended: the agent exited or the container was stopped.
    fn covers(&self, container: &str) -> bool {
        self.inspected.contains(container) || (self.everywhere && !self.blind.contains(container))
    }
}

/// Looks into the containers in a background thread while the process lives: the icon, the
/// panel and the window do not wait for `docker exec`, and they see the changes in the files
/// of the sessions, as from the hooks. There is one thread per process; repeated calls do
/// nothing.
pub fn watch(store: Store) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let _ = thread::Builder::new()
        .name("disp-observe".to_string())
        .spawn(move || {
            loop {
                sync(&store);
                thread::sleep(EVERY);
            }
        });
}

/// Checks the sessions in the containers against the files of the dispatcher: writes the
/// changes and sends notifications about them, as the hook does. From one process, at most
/// once per `EVERY` (with the command of the engine, once per `EXEC_EVERY`).
/// `DISP_CONTAINERS=0` turns the observer off, `exec` makes it look only with the command of
/// the engine. Before that, closes the Claude Code sessions that went to the background
/// (`crate::handover`) and updates the lists of the agents the sessions started
/// (`crate::agents`): the hooks do not report this either.
pub fn sync(store: &Store) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    static LAST_EXEC: Mutex<Option<Instant>> = Mutex::new(None);
    if !due(&LAST, EVERY) {
        return;
    }
    crate::handover::sweep(store);
    crate::agents::sweep(store);
    let settings = Settings::load(&store.paths.conf_file);
    let mode = settings.get("DISP_CONTAINERS");
    if mode == Some("0") {
        return;
    }
    let own = fs::read_link("/proc/self/ns/mnt")
        .ok()
        .filter(|_| mode != Some("exec"));
    let look = match own {
        Some(own) => {
            let mut look = scan(&Procs::scan(), &own.to_string_lossy());
            // Agents started in a container by another user: the command of the engine
            // looks there.
            if !look.blind.is_empty()
                && due(&LAST_EXEC, EXEC_EVERY)
                && let Some(engine) = exec::engine()
            {
                let blind: Vec<String> = look.blind.iter().cloned().collect();
                for container in blind {
                    if let Some(seen) = exec::inspect(&engine, &container) {
                        look.blind.remove(&container);
                        look.inspected.insert(container);
                        look.seen.extend(seen);
                    }
                }
            }
            look
        }
        // macOS: the containers are in a virtual machine, and their processes are not on
        // the host.
        None => {
            if !due(&LAST_EXEC, EXEC_EVERY) {
                return;
            }
            let Some(engine) = exec::engine() else {
                return;
            };
            exec::look(&engine)
        }
    };
    apply(store, &settings, &look, config::now());
}

/// Whether `every` has passed since the last time; if so, marks this time.
fn due(last: &Mutex<Option<Instant>>, every: Duration) -> bool {
    let Ok(mut last) = last.lock() else {
        return true;
    };
    if last.is_some_and(|at| at.elapsed() < every) {
        return false;
    }
    *last = Some(Instant::now());
    true
}

/// The sessions of agents in all containers of the snapshot `procs`. `own_mnt` is our own
/// file system namespace (`mnt:[…]`): the processes in it are not in a container.
pub fn scan(procs: &Procs, own_mnt: &str) -> Look {
    let mut look = Look {
        everywhere: true,
        ..Look::default()
    };
    // The Codex processes of one container with a shared Codex directory: they share the
    // sessions, and those are worth looking at from the start of the earliest process.
    let mut codex: HashMap<(String, String), (i64, PathBuf)> = HashMap::new();
    for proc in procs.list() {
        if proc.comm != "claude" && proc.comm != "codex" {
            continue;
        }
        let dir = procs.dir(proc.pid);
        // The cgroup of any process can be read, so the container is recognised by it first.
        let Some(container) = fs::read_to_string(dir.join("cgroup"))
            .ok()
            .as_deref()
            .and_then(container_id)
        else {
            continue;
        };
        match fs::read_link(dir.join("ns/mnt")) {
            Ok(mnt) if mnt.as_os_str() == own_mnt => continue,
            Ok(_) => {}
            // An agent of another user: nothing is known about it, but it is there.
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                look.blind.insert(container);
                continue;
            }
            // The process has exited in the meantime.
            Err(_) => continue,
        }
        let root = dir.join("root");
        if fs::read(dir.join("environ")).is_err() || fs::read_dir(&root).is_err() {
            look.blind.insert(container);
            continue;
        }
        let env = procs.environ(proc.pid);
        let home = env.get("HOME").cloned().unwrap_or_default();
        let setting = |key: &str, default: &str| {
            env.get(key)
                .filter(|value| !value.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("{home}/{default}"))
        };
        if proc.comm == "claude" {
            let config = setting("CLAUDE_CONFIG_DIR", ".claude");
            let pid = ns_pid(&dir).unwrap_or(proc.pid);
            let file = inside(&root, &format!("{config}/sessions/{pid}.json"));
            let Some((sid, cwd, state)) = fs::read_to_string(file)
                .ok()
                .and_then(|text| claude_file(&text, proc.start))
            else {
                continue;
            };
            look.seen.push(Seen {
                agent: "claude",
                log: claude_log(&config, &cwd, &sid),
                sid,
                cwd,
                container,
                state,
                activity: None,
                access: Access::Root(root),
            });
        } else {
            let since = procs.unix_start(proc);
            codex
                .entry((container, setting("CODEX_HOME", ".codex")))
                .and_modify(|(first, _)| *first = (*first).min(since))
                .or_insert((since, root));
        }
    }
    for ((container, home), (since, root)) in codex {
        look.seen
            .extend(codex_sessions(&root, &home, since, &container));
    }
    look
}

/// The container of a process by its cgroup: the first 12 characters of its ID. `None`: the
/// process is not in a container of a known engine.
fn container_id(cgroup: &str) -> Option<String> {
    cgroup.lines().find_map(|line| {
        let path = line.splitn(3, ':').nth(2)?;
        path.split('/').find_map(|part| {
            let id = ENGINES
                .iter()
                .find_map(|engine| part.strip_prefix(engine))
                .map(|rest| rest.trim_end_matches(".scope"))
                // cgroup v1: `/docker/<id>`.
                .unwrap_or(part);
            is_container_id(id).then(|| id[..12].to_string())
        })
    })
}

/// 64 hexadecimal characters: this is what the ID of a container looks like.
fn is_container_id(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A path inside the container, as the host sees it.
fn inside(root: &Path, path: &str) -> PathBuf {
    root.join(path.trim_start_matches('/'))
}

/// The pid of the process in its own namespace: the last one on the `NSpid` line.
fn ns_pid(proc_dir: &Path) -> Option<u32> {
    let status = fs::read_to_string(proc_dir.join("status")).ok()?;
    let line = status.lines().find(|line| line.starts_with("NSpid:"))?;
    line.split_whitespace().last()?.parse().ok()
}

/// The ID, the directory and the state of the session from the Claude Code file
/// `sessions/<pid>.json`. `start` is the start time of the process in ticks: the file may be
/// left over from an earlier process with the same pid.
fn claude_file(text: &str, start: u64) -> Option<(String, String, State)> {
    let file: Map<String, Value> = serde_json::from_str(text).ok()?;
    let recorded = file.get("procStart").and_then(|start| match start {
        Value::String(text) => text.parse::<u64>().ok(),
        other => other.as_u64(),
    });
    if recorded.is_some_and(|recorded| recorded != start) {
        return None;
    }
    let sid = hook::sanitize(file.get("sessionId")?.as_str()?);
    if sid.is_empty() {
        return None;
    }
    let cwd = file
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let state = match file.get("status").and_then(Value::as_str) {
        Some("busy") => State::Busy,
        Some("waiting") => State::Waiting(
            file.get("waitingFor")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
        _ => State::Idle,
    };
    Some((sid, cwd, state))
}

/// The transcript of a Claude Code session: `<config>/projects/<directory>/<session>.jsonl`,
/// where everything in the directory but Latin letters and digits is replaced by a hyphen.
fn claude_log(config: &str, cwd: &str, sid: &str) -> Log {
    let slug: String = cwd
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    Log::Claude {
        transcript: format!("{config}/projects/{slug}/{sid}.jsonl"),
    }
}

/// The Codex sessions with the directory `home` (a path inside the container with the root
/// `root`) whose rollouts changed since `since`.
fn codex_sessions(root: &Path, home: &str, since: i64, container: &str) -> Vec<Seen> {
    let index = format!("{home}/session_index.jsonl");
    rollouts(&inside(root, &format!("{home}/sessions")), since)
        .into_iter()
        .filter_map(|rollout| {
            let meta = codex_meta(&rollout)?;
            let state = codex_state(&rollout);
            let inner = rollout.strip_prefix(root).ok()?.to_string_lossy().into_owned();
            Some(Seen {
                agent: "codex",
                sid: meta.sid,
                cwd: meta.cwd,
                container: container.to_string(),
                state,
                activity: modified(&rollout),
                access: Access::Root(root.to_path_buf()),
                log: Log::Codex {
                    rollout: format!("/{inner}"),
                    index: index.clone(),
                },
            })
        })
        .collect()
}

/// The rollouts of Codex sessions (`<sessions>/YYYY/MM/DD/rollout-*.jsonl`) changed since
/// `since`. All days are looked at: the directory is named after the day the session was
/// created, and an old session can be continued too.
fn rollouts(sessions: &Path, since: i64) -> Vec<PathBuf> {
    let since_time = UNIX_EPOCH + Duration::from_secs(u64::try_from(since).unwrap_or(0));
    let numbered = |dir: &Path| -> Vec<(u32, PathBuf)> {
        fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| {
                        let number = entry.file_name().to_str()?.parse().ok()?;
                        Some((number, entry.path()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut found = Vec::new();
    for (_, year_dir) in numbered(sessions) {
        for (_, month_dir) in numbered(&year_dir) {
            for (_, day_dir) in numbered(&month_dir) {
                let Ok(files) = fs::read_dir(&day_dir) else {
                    continue;
                };
                for file in files.flatten() {
                    let name = file.file_name();
                    let name = name.to_string_lossy();
                    let changed = file
                        .metadata()
                        .and_then(|meta| meta.modified())
                        .is_ok_and(|modified| modified >= since_time);
                    if name.starts_with("rollout-") && name.ends_with(".jsonl") && changed {
                        found.push(file.path());
                    }
                }
            }
        }
    }
    found.sort();
    found
}

/// How much of one line of a rollout is kept: the type of an event and its turn come
/// first, and a line can be as long as the output of a tool.
const LINE_HEAD: usize = 64 * 1024;

/// Whether Codex shows turn `turn` of thread `thread` completed or aborted, by the
/// rollouts of the thread under `codex_home`.
///
/// A rollout is found by its name, `rollout-<time>-<thread>.jsonl`, whatever agent
/// started the thread, so a grandchild agent is found as well. A thread may have more
/// than one: a revert goes on in a new rollout, `rollout-<time>-<thread>_<rollout>.jsonl`,
/// and the end of the turn may be in either. Archiving moves them all to
/// `archived_sessions`, which is looked at when `sessions` has none, and in either
/// folder Codex compresses a rollout it has not touched for a week (`.jsonl.zst`). They
/// are found anew every time, so a rollout that appeared, moved or was compressed since
/// is read too.
pub(crate) fn codex_turn_ended(codex_home: &Path, thread: &str, turn: &str) -> bool {
    if thread.is_empty() || turn.is_empty() {
        return false;
    }
    let mut rollouts = dated_rollouts(&codex_home.join("sessions"), thread);
    if rollouts.is_empty() {
        rollouts = rollouts_in(&codex_home.join("archived_sessions"), thread);
    }
    rollouts.iter().any(|rollout| turn_ended_in(rollout, turn))
}

/// Whether rollout `rollout` shows turn `turn` completed or aborted. A rollout is read
/// once and then only as it grows, in pieces: of a line only its head is kept
/// (`LINE_HEAD`), and a line still being written is read the next time, whole. A
/// rollout Codex compressed (`.jsonl.zst`, one it has not touched for a week) no longer
/// grows: it is decompressed as it is read, once.
fn turn_ended_in(rollout: &Path, turn: &str) -> bool {
    /// What was read of a rollout: up to which byte, and the turns that ended there. For
    /// a compressed rollout, the size it had when it was read.
    struct Read {
        offset: u64,
        ended: HashSet<String>,
    }
    static READS: LazyLock<Mutex<HashMap<PathBuf, Read>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let Ok(mut reads) = READS.lock() else {
        return false;
    };
    let read = reads.entry(rollout.to_path_buf()).or_insert_with(|| Read {
        offset: 0,
        ended: HashSet::new(),
    });
    let Ok(file) = File::open(rollout) else {
        return read.ended.contains(turn);
    };
    let len = file.metadata().map_or(0, |meta| meta.len());
    if is_compressed(rollout) {
        if read.offset != len {
            read.ended.clear();
            if let Ok(decoder) = ruzstd::decoding::StreamingDecoder::new(file) {
                scan_ended(
                    &mut BufReader::with_capacity(LINE_HEAD, decoder),
                    &mut read.ended,
                );
            }
            read.offset = len;
        }
        return read.ended.contains(turn);
    }
    if len < read.offset {
        read.offset = 0;
        read.ended.clear();
    }
    let mut reader = BufReader::with_capacity(LINE_HEAD, file);
    if reader.seek(SeekFrom::Start(read.offset)).is_ok() {
        read.offset += scan_ended(&mut reader, &mut read.ended);
    }
    read.ended.contains(turn)
}

/// Whether `rollout` is one Codex compressed: `.jsonl.zst`.
fn is_compressed(rollout: &Path) -> bool {
    rollout
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".jsonl.zst"))
}

/// Reads the lines of a rollout from `reader` and adds the turns they end to `ended`.
/// Of a line only its first `LINE_HEAD` bytes are kept. Returns how many bytes the
/// whole lines took: a last line without its end is left for the next time.
fn scan_ended(reader: &mut impl BufRead, ended: &mut HashSet<String>) -> u64 {
    let mut head = Vec::new();
    let mut long = false;
    let mut at = 0;
    let mut whole = 0;
    loop {
        let (used, complete) = match reader.fill_buf() {
            Ok(chunk) if !chunk.is_empty() => {
                let newline = chunk.iter().position(|&byte| byte == b'\n');
                let part = &chunk[..newline.unwrap_or(chunk.len())];
                let room = LINE_HEAD.saturating_sub(head.len());
                head.extend_from_slice(&part[..part.len().min(room)]);
                long |= part.len() > room;
                (newline.map_or(chunk.len(), |at| at + 1), newline.is_some())
            }
            _ => break,
        };
        reader.consume(used);
        at += used as u64;
        if complete {
            if let Some(turn) = ended_turn(&head, long) {
                ended.insert(turn);
            }
            head.clear();
            long = false;
            whole = at;
        }
    }
    whole
}

/// How much of the end of a Codex rollout is read for the end of the session's own turn.
const TURN_TAIL: u64 = 1024 * 1024;

/// How a turn of a Codex thread ended, as its rollout shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TurnEnd {
    /// `task_complete` without an error.
    Completed,
    /// `task_complete` with an error: its message and its kind (`codex_error_info`, such
    /// as `usage_limit_exceeded`), and when a spent usage limit is restored, if that is
    /// known.
    Failed {
        message: String,
        kind: String,
        reset: Option<Reset>,
    },
    /// `turn_aborted`.
    Aborted,
}

/// When the usage limit behind a failed turn of Codex is restored ([`failure_reset`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reset {
    /// At this moment (unix seconds), by the counts of tokens of that limit
    /// ([`limit_spent_until`]).
    At(i64),
    /// As the message of the failure says it ([`retry_words`]): in the local time of
    /// Codex, whose time zone is not known here, so the words stay as they are.
    Said(String),
}

/// How turn `turn` ended by the end of rollout `rollout`; `None` while it goes on, or
/// when the rollout cannot be read.
///
/// Codex runs no hook when a turn ends with an error, such as a spent usage limit: it
/// only writes `task_complete` with `error` to the rollout. The end of the current turn
/// is the last thing a thread writes, apart from counters, so only the last
/// `TURN_TAIL` bytes are read: a line cut at their start is skipped, and a line without
/// its end yet is left for the next time. The answer is kept while the rollout keeps
/// its size.
pub(crate) fn codex_turn_end(rollout: &Path, turn: &str) -> Option<TurnEnd> {
    type Seen = HashMap<(PathBuf, String), (u64, Option<TurnEnd>)>;
    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut file = File::open(rollout).ok()?;
    let len = file.metadata().ok()?.len();
    let key = (rollout.to_path_buf(), turn.to_string());
    if let Ok(seen) = SEEN.lock()
        && let Some((size, end)) = seen.get(&key)
        && *size == len
    {
        return end.clone();
    }
    let from = len.saturating_sub(TURN_TAIL);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut tail = Vec::new();
    file.take(len - from).read_to_end(&mut tail).ok()?;
    let end = turn_end_in(&tail, from > 0, turn);
    if let Ok(mut seen) = SEEN.lock() {
        seen.retain(|(path, _), _| path != rollout);
        seen.insert(key, (len, end.clone()));
    }
    end
}

/// [`codex_turn_end`] over `tail`, the end of a rollout; `cut` when it does not start at
/// the start of the rollout, so its first line is only a part of one.
fn turn_end_in(tail: &[u8], cut: bool, turn: &str) -> Option<TurnEnd> {
    let whole = tail
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |at| at + 1);
    let mut lines = tail[..whole].split(|&byte| byte == b'\n');
    if cut {
        lines.next();
    }
    // Each usage limit (`limit_id`) as its latest count that shows its windows shows it:
    // a later count that shows it restored puts an earlier spent one aside.
    let mut limits: HashMap<String, Limit> = HashMap::new();
    for line in lines {
        let line = String::from_utf8_lossy(line);
        if !["rate_limits", "task_complete", "turn_aborted"]
            .iter()
            .any(|mark| line.contains(mark))
        {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if record.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        let Some(payload) = record.get("payload") else {
            continue;
        };
        let kind = payload.get("type").and_then(Value::as_str);
        if kind == Some("token_count") {
            if let Some(rates) = payload.get("rate_limits")
                && let Some(spent) = spent_until(rates)
            {
                let text = |key: &str| {
                    let value = rates.get(key).and_then(Value::as_str);
                    value.unwrap_or_default().trim().to_string()
                };
                let limit = Limit {
                    name: text("limit_name"),
                    until: spent,
                };
                limits.insert(text("limit_id"), limit);
            }
            continue;
        }
        if payload.get("turn_id").and_then(Value::as_str) != Some(turn) {
            continue;
        }
        match kind {
            Some("turn_aborted") => return Some(TurnEnd::Aborted),
            Some("task_complete") => {
                let Some(error) = payload.get("error").filter(|error| !error.is_null()) else {
                    return Some(TurnEnd::Completed);
                };
                let message = match error {
                    Value::String(text) => text.clone(),
                    _ => error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                };
                let kind = match error.get("codex_error_info") {
                    Some(Value::String(kind)) => kind.clone(),
                    Some(Value::Object(kinds)) => kinds.keys().next().cloned().unwrap_or_default(),
                    _ => String::new(),
                };
                let failed_at = record
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
                    .map(|time| time.timestamp());
                let reset = failure_reset(&limits, &message, failed_at);
                return Some(TurnEnd::Failed {
                    message,
                    kind,
                    reset,
                });
            }
            _ => {}
        }
    }
    None
}

/// When the usage limit behind failure `message`, written at `failed_at` (unix seconds,
/// if known), is restored. The time the message gives ([`retry_words`]) is the
/// failure's own: Codex takes it from the answer that refused the turn, and the counts
/// of tokens before it (`limits`) may show another reset for the same limit. That time
/// is a time of the clock in the local time of Codex, without its offset, so it names
/// no moment here: the same words mean another moment in another time zone, and two
/// moments in one when the clocks go back. The words are kept as they are, even when a
/// reset of the counts reads the same; the time of the counts ([`limit_spent_until`])
/// is taken only when the message gives none.
fn failure_reset(
    limits: &HashMap<String, Limit>,
    message: &str,
    failed_at: Option<i64>,
) -> Option<Reset> {
    match retry_words(message) {
        Some(words) => Some(Reset::Said(words)),
        None => limit_spent_until(limits, message, failed_at).map(Reset::At),
    }
}

/// What the counts of tokens of a rollout last showed about one usage limit: its name
/// (`limit_name`), by which a failure names it, and until when it is spent, if it is.
struct Limit {
    name: String,
    until: Option<i64>,
}

/// When failure `message` says to try again, in its own words. Codex writes the time
/// it knows into the message of a spent usage limit, in its local time: "… try again
/// at Dec 10th, 2026 9:49 AM.", or only "9:49 AM" on the day of the failure.
fn retry_words(message: &str) -> Option<String> {
    const MARK: &str = "try again at ";
    // The lower case of ASCII letters keeps the byte offsets of the message.
    let at = message.to_ascii_lowercase().rfind(MARK)? + MARK.len();
    let words = message[at..].trim().trim_end_matches('.').trim_end();
    (!words.is_empty()).then(|| words.to_string())
}

/// Until when the usage limit behind failure `message` is spent, by the counts of
/// tokens before it (`limits`), when it is clear which limit that is: the one the
/// message names ("You've hit your usage limit for <name>. …"), or, when it names
/// none, the only one still spent when the failure was written (`failed_at`, unix
/// seconds, if known). Several limits may be spent at once, each until its own time.
fn limit_spent_until(
    limits: &HashMap<String, Limit>,
    message: &str,
    failed_at: Option<i64>,
) -> Option<i64> {
    const MARK: &str = "usage limit for ";
    let spent = |limit: &Limit| {
        limit
            .until
            .filter(|until| failed_at.is_none_or(|at| *until > at))
    };
    if let Some(at) = message.find(MARK) {
        let rest = &message[at + MARK.len()..];
        let name = rest.split_once(". ").map_or(rest, |(name, _)| name).trim();
        return limits
            .iter()
            .find(|(id, limit)| {
                id.eq_ignore_ascii_case(name) || limit.name.eq_ignore_ascii_case(name)
            })
            .and_then(|(_, limit)| spent(limit));
    }
    let mut spent = limits.values().filter_map(spent);
    let only = spent.next();
    if spent.next().is_some() { None } else { only }
}

/// What usage limit `limits` (`rate_limits` of a count of tokens) shows: `None` when it
/// shows none of its windows, as a count of another limit may; otherwise when its spent
/// windows are restored, the latest of them, or `Some(None)` when none is spent.
fn spent_until(limits: &Value) -> Option<Option<i64>> {
    let windows: Vec<&Value> = ["primary", "secondary"]
        .iter()
        .filter_map(|window| limits.get(window))
        .filter(|window| window.is_object())
        .collect();
    if windows.is_empty() {
        return None;
    }
    let spent = windows
        .into_iter()
        .filter(|window| {
            window
                .get("used_percent")
                .and_then(Value::as_f64)
                .is_some_and(|used| used >= 100.0)
        })
        .filter_map(|window| window.get("resets_at").and_then(Value::as_i64))
        .max();
    Some(spent)
}

/// The turn that a line of a Codex rollout ends: `turn_id` of `task_complete` or
/// `turn_aborted`. `head` is the line, or only its head when it is `long`.
fn ended_turn(head: &[u8], long: bool) -> Option<String> {
    let line = String::from_utf8_lossy(head);
    if !line.contains("task_complete") && !line.contains("turn_aborted") {
        return None;
    }
    if long {
        return ended_turn_by_head(&line);
    }
    let record: Value = serde_json::from_str(&line).ok()?;
    if record.get("type")? != "event_msg" {
        return None;
    }
    let payload = record.get("payload")?;
    let kind = payload.get("type")?.as_str()?;
    if kind != "task_complete" && kind != "turn_aborted" {
        return None;
    }
    Some(payload.get("turn_id")?.as_str()?.to_string())
}

/// [`ended_turn`] for a line too long to keep whole, such as a `task_complete` with a
/// long last message. Codex writes the type of the record, the type of the event and its
/// turn before anything long. Inside a string a quote is escaped, so a key found here is
/// a key of the record, not text that quotes one.
fn ended_turn_by_head(line: &str) -> Option<String> {
    let payload = line.find(r#""payload":"#)?;
    if !line[..payload].contains(r#""type":"event_msg""#) {
        return None;
    }
    let event = &line[payload..];
    if !event.starts_with(r#""payload":{"type":"task_complete""#)
        && !event.starts_with(r#""payload":{"type":"turn_aborted""#)
    {
        return None;
    }
    let key = r#""turn_id":""#;
    let id = &event[event.find(key)? + key.len()..];
    Some(id[..id.find('"')?].to_string())
}

/// The rollouts of Codex thread `thread` in the dated folders of `sessions`, from the
/// day before the thread was made, as its id tells (a UUIDv7), or from the start when it
/// does not.
fn dated_rollouts(sessions: &Path, thread: &str) -> Vec<PathBuf> {
    let since = thread_day(thread).map(|day| day - 1);
    let numbered = |dir: &Path| -> Vec<(i64, PathBuf)> {
        fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| {
                        let number = entry.file_name().to_str()?.parse().ok()?;
                        Some((number, entry.path()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut found = Vec::new();
    for (year, year_dir) in numbered(sessions) {
        for (month, month_dir) in numbered(&year_dir) {
            for (day, day_dir) in numbered(&month_dir) {
                if since.is_some_and(|since| days_from_civil(year, month, day) < since) {
                    continue;
                }
                found.extend(rollouts_in(&day_dir, thread));
            }
        }
    }
    found
}

/// The rollouts of Codex thread `thread` right in folder `dir`, by the names Codex
/// gives them: `rollout-<time>-<thread>.jsonl`, or `…-<thread>_<rollout>.jsonl` for one
/// a revert started, and either with `.zst` after it once Codex compressed it.
fn rollouts_in(dir: &Path, thread: &str) -> Vec<PathBuf> {
    let Ok(files) = fs::read_dir(dir) else {
        return Vec::new();
    };
    files
        .flatten()
        .map(|file| file.path())
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return false;
            };
            let Some(core) = name.strip_prefix("rollout-").and_then(|rest| {
                rest.strip_suffix(".jsonl.zst")
                    .or_else(|| rest.strip_suffix(".jsonl"))
            }) else {
                return false;
            };
            let ids = core.get(20..).filter(|_| core.get(19..20) == Some("-"));
            ids.is_some_and(|ids| {
                ids.strip_prefix(thread)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('_'))
            })
        })
        .collect()
}

/// The day a thread of Codex was made, in days since 1970, by its id: a UUIDv7 starts
/// with the time in milliseconds. `None` for an id of another kind.
fn thread_day(thread: &str) -> Option<i64> {
    let hex: String = thread.chars().filter(|ch| *ch != '-').collect();
    if hex.len() != 32 || hex.get(12..13) != Some("7") {
        return None;
    }
    let millis = i64::from_str_radix(hex.get(..12)?, 16).ok()?;
    Some(millis / 86_400_000)
}

/// Days since 1970-01-01 of a date of the proleptic Gregorian calendar (H. Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let of_cycle = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + of_cycle - 719_468
}

/// The time the file was modified, in unix seconds.
fn modified(path: &Path) -> Option<i64> {
    let time = fs::metadata(path).ok()?.modified().ok()?;
    i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}

/// The first line of a Codex rollout: the ID and the directory of the session.
#[derive(Clone, Debug)]
struct Meta {
    sid: String,
    cwd: String,
}

/// The ID and the directory of a Codex session from the first line of its rollout. `None`:
/// not the rollout of a session, or a service thread (a Guardian check, a subagent): their
/// source is an object, while that of the sessions of a person is a string (`vscode`, `cli`).
fn codex_meta(rollout: &Path) -> Option<Meta> {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, Option<Meta>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    if let Some(known) = CACHE.lock().ok().and_then(|cache| cache.get(rollout).cloned()) {
        return known;
    }
    let mut line = String::new();
    BufReader::new(File::open(rollout).ok()?)
        .read_line(&mut line)
        .ok()?;
    // The first line is not written in full yet: the session is only being created, so it
    // is looked at again the next time.
    let first = serde_json::from_str::<Value>(&line).ok()?;
    let meta = (|| {
        let payload = first.get("payload")?;
        let user = first.get("type")? == "session_meta" && payload.get("source")?.is_string();
        let sid = hook::sanitize(payload.get("id")?.as_str()?);
        (user && !sid.is_empty()).then(|| Meta {
            sid,
            cwd: payload
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        })
    })();
    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(rollout.to_path_buf(), meta.clone());
    }
    meta
}

/// A child agent of Codex: the first line of its rollout.
#[derive(Clone, Debug)]
struct Child {
    id: String,
    parent: String,
    name: String,
    task: String,
    started: i64,
}

/// The child agents of the Codex sessions `parents` (session ID → the start of its turn) by
/// the rollouts in the directory `sessions`. The first line of the rollout of an agent refers
/// to the parent session: `source.subagent.thread_spawn.parent_thread_id`. The service threads
/// of Codex (Guardian checks) do not count as agents of the session. An agent works while a
/// turn goes on in its rollout and the rollout changed no more than `stale` seconds ago.
pub(crate) fn codex_children(
    sessions: &Path,
    parents: &HashMap<String, i64>,
    now: i64,
    stale: i64,
) -> HashMap<String, Vec<SubAgent>> {
    let mut out: HashMap<String, Vec<SubAgent>> = HashMap::new();
    // A working agent may have started before the current turn of the parent too: the whole
    // window in which it may still count as working is looked at as well.
    let Some(since) = parents.values().min().map(|&turn| turn.min(now - stale)) else {
        return out;
    };
    for rollout in rollouts(sessions, since) {
        let Some(child) = codex_child(&rollout) else {
            continue;
        };
        if !parents.contains_key(&child.parent) {
            continue;
        }
        let updated = modified(&rollout).unwrap_or(0);
        let running = codex_state(&rollout) == State::Busy && now - updated <= stale;
        out.entry(child.parent).or_default().push(SubAgent {
            id: child.id,
            kind: child.name,
            what: child.task,
            background: false,
            running,
            started: if child.started > 0 {
                child.started
            } else {
                updated
            },
            updated,
            transcript: None,
        });
    }
    out
}

/// A child agent of Codex by the first line of its rollout; `None`: not the rollout of a
/// child agent.
fn codex_child(rollout: &Path) -> Option<Child> {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, Option<Child>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    if let Some(known) = CACHE
        .lock()
        .ok()
        .and_then(|cache| cache.get(rollout).cloned())
    {
        return known;
    }
    let mut line = String::new();
    BufReader::new(File::open(rollout).ok()?)
        .read_line(&mut line)
        .ok()?;
    // The first line is not written in full yet: it is looked at again the next time.
    let first = serde_json::from_str::<Value>(&line).ok()?;
    let child = (|| {
        if first.get("type")? != "session_meta" {
            return None;
        }
        let payload = first.get("payload")?;
        let spawn = payload
            .get("source")?
            .get("subagent")?
            .get("thread_spawn")?;
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        // The path of the agent in the tree: `/root` is the session itself, `/root/errors`
        // the agent "errors".
        let path = text(spawn, "agent_path");
        let task = path.strip_prefix("/root/").unwrap_or(&path).to_string();
        let name = [text(spawn, "agent_nickname"), text(spawn, "agent_role")]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or_default();
        let started = payload
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
            .map_or(0, |time| time.timestamp());
        Some(Child {
            id: hook::sanitize(&text(payload, "id")),
            parent: hook::sanitize(&text(spawn, "parent_thread_id")),
            name,
            task,
            started,
        })
    })();
    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(rollout.to_path_buf(), child.clone());
    }
    child
}

/// Whether a turn goes on in a Codex session: the last of `task_started`, `task_complete`,
/// `turn_aborted` in the rollout. While the rollout has not changed, the answer is taken
/// from memory.
fn codex_state(rollout: &Path) -> State {
    type Stamp = (u64, SystemTime);
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, (Stamp, State)>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let stamp = fs::metadata(rollout)
        .ok()
        .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
    if let Some(stamp) = stamp
        && let Some((known, state)) = CACHE
            .lock()
            .ok()
            .and_then(|cache| cache.get(rollout).cloned())
        && known == stamp
    {
        return state;
    }
    let (lines, whole) = tail_lines(rollout, TAIL_BYTES);
    // The words may also occur in the text of a message: only the type counts as an event.
    let last = lines.iter().rev().find_map(|line| {
        TURN_EVENTS
            .iter()
            .any(|kind| line.contains(kind))
            .then(|| event_kind(line))
            .flatten()
            .filter(|kind| TURN_EVENTS.contains(&kind.as_str()))
    });
    let state = turn_state(last.as_deref(), whole);
    if let (Some(stamp), Ok(mut cache)) = (stamp, CACHE.lock()) {
        cache.insert(rollout.to_path_buf(), (stamp, state.clone()));
    }
    state
}

/// The state of a Codex session by the last turn event; `whole`: the rollout was read in
/// full.
fn turn_state(last: Option<&str>, whole: bool) -> State {
    match last {
        Some("task_started") => State::Busy,
        Some(_) => State::Idle,
        // The tail of the rollout has no change of turn: the turn goes on so long that the
        // rollout grew past what was read. A rollout without a single turn: the session has
        // just opened.
        None if !whole => State::Busy,
        None => State::Idle,
    }
}

/// The type of the Codex event in a line of the rollout (`event_msg` with `payload.type`).
fn event_kind(line: &str) -> Option<String> {
    let record: Value = serde_json::from_str(line).ok()?;
    if record.get("type")? != "event_msg" {
        return None;
    }
    Some(record.get("payload")?.get("type")?.as_str()?.to_string())
}

/// The lines from the last `bytes` bytes of the file, without the first incomplete one; and
/// whether the file was read in full.
pub(crate) fn tail_lines(path: &Path, bytes: u64) -> (Vec<String>, bool) {
    let Ok(mut file) = File::open(path) else {
        return (Vec::new(), true);
    };
    let len = file.metadata().map_or(0, |meta| meta.len());
    let from = len.saturating_sub(bytes);
    if file.seek(SeekFrom::Start(from)).is_err() {
        return (Vec::new(), true);
    }
    let mut data = Vec::new();
    if file.read_to_end(&mut data).is_err() {
        return (Vec::new(), true);
    }
    let mut lines: Vec<String> = String::from_utf8_lossy(&data)
        .lines()
        .map(str::to_string)
        .collect();
    if from > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    (lines, from == 0)
}

impl Seen {
    /// The prompt, the answer, the title and the task of the session from what the agent
    /// writes.
    fn details(&self) -> Details {
        match &self.access {
            Access::Root(root) => {
                let read = |path: &str, bytes| tail_lines(&inside(root, path), bytes).0;
                let mut details = self.log.details(&self.sid, read);
                details.project = Some(detect::project(
                    &inside(root, &self.cwd).to_string_lossy(),
                ));
                details
            }
            Access::Exec(engine) => {
                exec::details(engine, &self.container, &self.log, &self.sid, &self.cwd)
            }
        }
    }
}

impl Log {
    /// The prompt, the answer and the title of the session; `read` gives the lines from the
    /// end of a file of the container, no more than the given number of bytes.
    fn details(&self, sid: &str, read: impl Fn(&str, u64) -> Vec<String>) -> Details {
        match self {
            Log::Claude { transcript } => claude_details(&read(transcript, TAIL_BYTES)),
            Log::Codex { rollout, index } => codex_details(
                &read(rollout, TAIL_BYTES),
                &read(index, INDEX_BYTES),
                sid,
            ),
        }
    }
}

/// The last prompt, the last answer and the title from the lines of a Claude Code
/// transcript: the records `last-prompt`, `assistant` and `ai-title`.
fn claude_details(lines: &[String]) -> Details {
    let mut details = Details::default();
    for line in lines.iter().rev() {
        let wanted = (details.prompt.is_none() && line.contains("\"last-prompt\""))
            || (details.title.is_none() && line.contains("\"ai-title\""))
            || (details.reply.is_none() && line.contains("\"assistant\""));
        if !wanted {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match record.get("type").and_then(Value::as_str) {
            Some("last-prompt") if details.prompt.is_none() => {
                details.prompt = text_field(&record, "lastPrompt");
            }
            Some("ai-title") if details.title.is_none() => {
                details.title = text_field(&record, "aiTitle");
            }
            Some("assistant") if details.reply.is_none() => {
                details.reply = record
                    .get("message")
                    .and_then(|message| message.get("content"))
                    .and_then(texts);
            }
            _ => {}
        }
        if details.prompt.is_some() && details.title.is_some() && details.reply.is_some() {
            break;
        }
    }
    details
}

/// The last prompt and the last answer from the lines of a Codex rollout, the title from the
/// lines of the list of its sessions.
fn codex_details(rollout: &[String], index: &[String], sid: &str) -> Details {
    let mut details = Details::default();
    for line in rollout.iter().rev() {
        let wanted = (details.reply.is_none() && line.contains("\"task_complete\""))
            || (details.prompt.is_none() && line.contains("\"user\""));
        if !wanted {
            continue;
        }
        let Some(payload) = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|record| record.get("payload").cloned())
        else {
            continue;
        };
        match payload.get("type").and_then(Value::as_str) {
            Some("task_complete") if details.reply.is_none() => {
                details.reply = text_field(&payload, "last_agent_message");
            }
            // The messages on behalf of the person that Codex itself puts in (the
            // environment, AGENTS.md) start with markup: they are skipped.
            Some("message")
                if details.prompt.is_none()
                    && payload.get("role").and_then(Value::as_str) == Some("user") =>
            {
                details.prompt = payload
                    .get("content")
                    .and_then(texts)
                    .filter(|text| !text.starts_with('<') && !text.starts_with("# AGENTS.md"));
            }
            _ => {}
        }
        if details.prompt.is_some() && details.reply.is_some() {
            break;
        }
    }
    details.title = index.iter().rev().find_map(|line| {
        let record: Value = serde_json::from_str(line).ok()?;
        (record.get("id")?.as_str()? == sid)
            .then(|| text_field(&record, "thread_name"))
            .flatten()
    });
    details
}

/// A non-empty string field, as one line.
fn text_field(record: &Value, key: &str) -> Option<String> {
    record
        .get(key)
        .and_then(Value::as_str)
        .map(oneline)
        .filter(|text| !text.is_empty())
}

/// The text of a message: a string, or the text parts of a list.
fn texts(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };
    Some(oneline(&text)).filter(|text| !text.is_empty())
}

/// Applies a look into the containers to the store: writes the changes as hook events and
/// closes the sessions that are gone. Returns how many records changed.
pub fn apply(store: &Store, settings: &Settings, look: &Look, now: i64) -> usize {
    // One session in two processes (the VS Code window was opened again) counts once.
    let mut known = HashSet::new();
    let seen: Vec<&Seen> = look
        .seen
        .iter()
        .filter(|one| known.insert((one.agent, one.sid.as_str())))
        .collect();
    if !seen.is_empty() && store.ensure_dirs().is_err() {
        return 0;
    }
    let mut changed = 0;
    for one in &seen {
        if update(store, settings, one, now).unwrap_or(false) {
            changed += 1;
        }
    }
    for (file, session) in store.all() {
        let vanished = !session.ended
            && session
                .container
                .as_deref()
                .is_some_and(|container| look.covers(container))
            && !known.contains(&(session.agent.as_str(), session.session_id.as_str()));
        if vanished && end(store, settings, &file, now).unwrap_or(false) {
            changed += 1;
        }
    }
    changed
}

/// Which hook event means the change from the record `old` to the state `state`.
/// `None`: there is no change.
fn action_for(old: Option<&Session>, state: &State) -> Option<Action> {
    let Some(old) = old else {
        return Some(match state {
            State::Busy => Action::Prompt,
            State::Waiting(_) => Action::Notice,
            State::Idle => Action::Start,
        });
    };
    match state {
        // The wait is over: the turn goes on; otherwise this is a new turn.
        State::Busy => match old.status {
            Status::Working if !old.ended => None,
            Status::Waiting | Status::Working => Some(Action::Tool),
            _ => Some(Action::Prompt),
        },
        State::Waiting(_) => (old.status != Status::Waiting || old.ended).then_some(Action::Notice),
        State::Idle => match old.status {
            Status::Working | Status::Waiting => Some(Action::Stop),
            // The session was opened again (the window was reloaded): it is in sight again.
            _ => old.ended.then_some(Action::Start),
        },
    }
}

/// The data of the event, as a hook would send them.
fn payload(action: Action, state: &State, details: &Details) -> Map<String, Value> {
    let mut payload = Map::new();
    let mut put = |key: &str, value: &str| {
        payload.insert(key.to_string(), Value::from(value));
    };
    match action {
        Action::Prompt => put("prompt", details.prompt.as_deref().unwrap_or_default()),
        Action::Notice => {
            let reason = match state {
                State::Waiting(reason) => reason.as_str(),
                _ => "",
            };
            put("notification_type", "permission_prompt");
            put("message", &waiting_detail(reason));
        }
        Action::Stop => {
            if let Some(reply) = &details.reply {
                put("last_assistant_message", reply);
            }
        }
        Action::End => put("reason", "gone"),
        _ => {}
    }
    payload
}

/// What the agent waits for, for the WHAT column.
fn waiting_detail(reason: &str) -> String {
    match reason {
        "permission prompt" | "" => tr!("permission", "разрешение", "дозвіл"),
        "input needed" => tr!("needs an answer", "нужен ответ", "потрібна відповідь"),
        "dialog open" => tr!("dialog open", "открыт диалог", "відкрито діалог"),
        other => other.to_string(),
    }
}

/// Where the session runs: the container, by the first eight characters of its ID.
fn place(container: &str) -> String {
    let id = container.get(..8).unwrap_or(container);
    tr!("container {id}", "контейнер {id}", "контейнер {id}")
}

/// Writes the change in the session `seen`, if there is one.
fn update(store: &Store, settings: &Settings, seen: &Seen, now: i64) -> Result<bool> {
    let file = store.session_file(seen.agent, &seen.sid);
    let before = store::read_session(&file);
    // The hooks already keep the session (the container shares the state directory with the
    // host): it is left alone.
    if before.as_ref().is_some_and(|old| old.container.is_none()) {
        return Ok(false);
    }
    let Some(planned) = action_for(before.as_ref(), &seen.state) else {
        return touch(store, &file, before.as_ref(), seen, now);
    };
    // The transcript and git are read before the lock: this takes the longest.
    let details = seen.details();
    let fresh = before.is_none() || matches!(planned, Action::Start | Action::Prompt);
    let (task, branch) = if fresh {
        details
            .project
            .clone()
            .unwrap_or_else(|| (detect::base_name(&seen.cwd), String::new()))
    } else {
        (String::new(), String::new())
    };
    let ctx = Context {
        agent: seen.agent.to_string(),
        sid: seen.sid.clone(),
        cwd: seen.cwd.clone(),
        root: seen.cwd.clone(),
        project: None,
        task,
        branch,
        fresh,
        place: place(&seen.container),
        now,
        now_ms: None,
        notify_min_sec: settings.int("DISP_NOTIFY_MIN_SEC", 120),
        auto_ok_on_exit: false,
        agent_title: details.title.clone(),
        process: None,
        // The transcript is inside the container: a hand-over to the background is not
        // tracked there.
        transcript: String::new(),
        waiting_agents: 0,
    };
    let lock = store.lock()?;
    // Another process may have written the change already: the icon and the panel look on
    // their own.
    let old = store::read_session(&file);
    let Some(action) = action_for(old.as_ref(), &seen.state) else {
        return Ok(false);
    };
    let mut outcome = hook::step(
        old.as_ref(),
        &payload(action, &seen.state, &details),
        action,
        &ctx,
    );
    outcome.state.container = Some(seen.container.clone());
    store::write_session(&file, &outcome.state)?;
    if let Some(event) = &outcome.event {
        store.append_event(event)?;
    }
    drop(lock);
    if let Some(note) = &outcome.note {
        notify::send(note, settings);
    }
    Ok(true)
}

/// Updates the time of a working session once per `TOUCH_SEC`: the agent is busy, though
/// nothing changes. A Codex session lives while its rollout is being written: the time is
/// taken from it, and a session whose agent is gone becomes silent in time rather than
/// working forever.
fn touch(
    store: &Store,
    file: &Path,
    before: Option<&Session>,
    seen: &Seen,
    now: i64,
) -> Result<bool> {
    let alive = seen.activity.unwrap_or(now).min(now);
    let stale = |session: &Session| {
        session.status == Status::Working && alive - session.updated >= TOUCH_SEC
    };
    if seen.state != State::Busy || !before.is_some_and(stale) {
        return Ok(false);
    }
    let _lock = store.lock()?;
    let Some(mut session) = store::read_session(file).filter(stale) else {
        return Ok(false);
    };
    session.updated = alive;
    store::write_session(file, &session)?;
    Ok(true)
}

/// Closes a session from a container that is no longer seen: the process of the agent
/// exited or the container was stopped.
fn end(store: &Store, settings: &Settings, file: &Path, now: i64) -> Result<bool> {
    let lock = store.lock()?;
    let Some(old) = store::read_session(file).filter(|old| !old.ended && old.container.is_some())
    else {
        return Ok(false);
    };
    let ctx = Context {
        agent: old.agent.clone(),
        sid: old.session_id.clone(),
        place: old.place.clone(),
        now,
        notify_min_sec: settings.int("DISP_NOTIFY_MIN_SEC", 120),
        ..Context::default()
    };
    let outcome = hook::step(
        Some(&old),
        &payload(Action::End, &State::Idle, &Details::default()),
        Action::End,
        &ctx,
    );
    store::write_session(file, &outcome.state)?;
    if let Some(event) = &outcome.event {
        store.append_event(event)?;
    }
    drop(lock);
    Ok(true)
}

#[cfg(test)]
mod tests;
