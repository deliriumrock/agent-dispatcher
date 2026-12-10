//! Агенты в контейнерах: их видно без хуков и без настройки самих контейнеров.
//!
//! Хуки сообщают о сессии изнутри агента. В контейнере их обычно нет, а если и есть, то
//! пишут в каталог состояния контейнера. Наблюдатель смотрит в контейнер снаружи и по
//! файлам агента узнаёт, что тот делает:
//!
//! - Claude Code ведёт на каждый процесс `~/.claude/sessions/<pid>.json`: номер сессии,
//!   каталог и `status` — `busy`, `waiting` (причина — в `waitingFor`) или `idle`;
//! - Codex пишет журнал сессии `~/.codex/sessions/…/rollout-*.jsonl`: ход начался
//!   (`task_started`) и закончился (`task_complete`). Запросы разрешения в журнал не
//!   попадают, поэтому Codex, ждущий разрешения, выглядит работающим.
//!
//! Заглянуть в контейнер можно двумя путями. На Linux ядро у контейнера общее с хостом:
//! его процессы видны в `/proc`, а файлы — через `/proc/<pid>/root`, если агент запущен
//! от того же пользователя (dev-контейнеры так и делают). Контейнер узнаётся по cgroup
//! движка (Docker, Podman, containerd, CRI-O), так что агенты в песочницах вроде snap
//! и flatpak, у которых свои хуки, сюда не попадают. Где так не видно — на macOS, где
//! контейнеры живут в виртуальной машине, или в контейнере под другим пользователем, —
//! смотрит сам движок: `docker exec` (или `podman exec`), см. `exec`.
//!
//! Замеченные перемены становятся теми же событиями, что присылают хуки (`hook::step`):
//! уведомления, журнал смен статуса и приёмка работают как обычно.

mod exec;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Local, TimeZone};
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

/// Как часто смотреть в контейнеры через `/proc` из одного процесса.
const EVERY: Duration = Duration::from_secs(2);
/// Как часто смотреть командой движка: каждый взгляд — запуск `docker exec`.
const EXEC_EVERY: Duration = Duration::from_secs(5);
/// Раз в сколько секунд обновлять время у сессии, которая всё ещё работает: иначе через
/// `DISP_STALE_MIN` минут без событий она числилась бы молчащей.
const TOUCH_SEC: i64 = 60;
/// Сколько байт с конца журнала читать в поисках промпта, ответа и смены хода.
const TAIL_BYTES: u64 = 2 * 1024 * 1024;
/// Сколько байт с конца списка сессий Codex читать в поисках названия.
const INDEX_BYTES: u64 = 256 * 1024;
/// События журнала Codex, которые отмечают границы хода.
const TURN_EVENTS: [&str; 3] = ["task_started", "task_complete", "turn_aborted"];
/// Префиксы cgroup, по которым узнаётся контейнер: Docker, Podman, containerd, CRI-O.
const ENGINES: [&str; 4] = ["docker-", "libpod-", "cri-containerd-", "crio-"];

/// Что делает агент, замеченный в контейнере.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Идёт ход.
    Busy,
    /// Ждёт человека; причина словами агента (`permission prompt`, `input needed`).
    Waiting(String),
    /// Хода нет: закончен или ещё не начинался.
    Idle,
}

/// Что агент пишет о сессии; пути — внутри контейнера.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Log {
    /// Транскрипт Claude Code.
    Claude { transcript: String },
    /// Журнал сессии Codex и список названий его сессий.
    Codex { rollout: String, index: String },
}

/// Как добраться до файлов контейнера.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Access {
    /// Напрямую: корень файловой системы контейнера, как его видно с хоста
    /// (`/proc/<pid>/root`).
    Root(PathBuf),
    /// Командой движка: программа `docker` или `podman`.
    Exec(PathBuf),
}

/// Сессия агента в контейнере.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    /// Агент: `claude` или `codex`.
    pub agent: &'static str,
    /// Идентификатор сессии.
    pub sid: String,
    /// Каталог сессии внутри контейнера.
    pub cwd: String,
    /// Контейнер: первые 12 знаков его идентификатора, как в `docker ps`.
    pub container: String,
    /// Что агент делает.
    pub state: State,
    /// Когда агент последний раз писал журнал сессии, unix-секунды. У Codex только это
    /// и говорит, что ход ещё идёт: журнал не связан с процессом. `None` — за сессией
    /// стоит проверенный процесс (Claude Code).
    pub activity: Option<i64>,
    access: Access,
    log: Log,
}

/// Промпт, ответ, название сессии и задача: их читаем, только когда что-то изменилось.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Details {
    prompt: Option<String>,
    reply: Option<String>,
    title: Option<String>,
    /// Задача и ветка git по каталогу сессии.
    project: Option<(String, String)>,
}

/// Что удалось увидеть за один взгляд в контейнеры.
#[derive(Clone, Debug, Default)]
pub struct Look {
    /// Замеченные сессии.
    pub seen: Vec<Seen>,
    /// Смотрели во все контейнеры, кроме `blind`; иначе — только в `inspected`.
    pub everywhere: bool,
    /// Контейнеры с агентами, в которые заглянуть не удалось.
    pub blind: HashSet<String>,
    /// Контейнеры, в которые заглянули командой движка.
    pub inspected: HashSet<String>,
}

impl Look {
    /// Известно ли о контейнере всё: тогда его сессия, которой нет среди замеченных,
    /// закончилась — агент вышел или контейнер остановлен.
    fn covers(&self, container: &str) -> bool {
        self.inspected.contains(container) || (self.everywhere && !self.blind.contains(container))
    }
}

/// Смотрит в контейнеры в фоновом потоке, пока жив процесс: значок, панель и окно
/// не ждут `docker exec`, а перемены видят по файлам сессий, как от хуков. Поток один
/// на процесс, повторные вызовы ничего не делают.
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

/// Сверяет сессии в контейнерах с файлами диспетчера: перемены записывает и рассылает
/// о них уведомления, как хук. Из одного процесса — не чаще раза в `EVERY` (командой
/// движка — раз в `EXEC_EVERY`). `DISP_CONTAINERS=0` выключает наблюдение, `exec` —
/// смотрит только командой движка. Перед этим закрывает сессии Claude Code, ушедшие
/// в фон (`crate::handover`), и обновляет списки агентов, которых запустили сессии
/// (`crate::agents`): об этом хуки тоже не сообщают.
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
            // Агенты, запущенные в контейнере другим пользователем: туда — командой движка.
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
        // macOS: контейнеры в виртуальной машине, их процессов на хосте нет.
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

/// Прошло ли с прошлого раза `every`; если да, отмечает этот раз.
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

/// Сессии агентов во всех контейнерах снимка `procs`. `own_mnt` — своё пространство
/// имён файловой системы (`mnt:[…]`): процессы в нём — не в контейнере.
pub fn scan(procs: &Procs, own_mnt: &str) -> Look {
    let mut look = Look {
        everywhere: true,
        ..Look::default()
    };
    // Процессы Codex одного контейнера с общим каталогом Codex: сессии у них общие,
    // а смотреть их стоит с запуска самого раннего.
    let mut codex: HashMap<(String, String), (i64, PathBuf)> = HashMap::new();
    for proc in procs.list() {
        if proc.comm != "claude" && proc.comm != "codex" {
            continue;
        }
        let dir = procs.dir(proc.pid);
        // cgroup читается у любого процесса, поэтому контейнер узнаём по ней первой.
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
            // Агент другого пользователя: о нём ничего не известно, но он есть.
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                look.blind.insert(container);
                continue;
            }
            // Процесс успел завершиться.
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

/// Контейнер процесса по его cgroup: первые 12 знаков идентификатора. `None` — процесс
/// не в контейнере известного движка.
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

/// 64 шестнадцатеричных знака: так выглядит идентификатор контейнера.
fn is_container_id(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Путь внутри контейнера, как его видно с хоста.
fn inside(root: &Path, path: &str) -> PathBuf {
    root.join(path.trim_start_matches('/'))
}

/// Номер процесса в его собственном пространстве имён: последний в строке `NSpid`.
fn ns_pid(proc_dir: &Path) -> Option<u32> {
    let status = fs::read_to_string(proc_dir.join("status")).ok()?;
    let line = status.lines().find(|line| line.starts_with("NSpid:"))?;
    line.split_whitespace().last()?.parse().ok()
}

/// Номер, каталог и состояние сессии из файла Claude Code `sessions/<pid>.json`.
/// `start` — время запуска процесса в тиках: файл мог остаться от прежнего процесса
/// с тем же номером.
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

/// Транскрипт сессии Claude Code: `<config>/projects/<каталог>/<сессия>.jsonl`, где
/// в каталоге всё, кроме латинских букв и цифр, заменено дефисом.
fn claude_log(config: &str, cwd: &str, sid: &str) -> Log {
    let slug: String = cwd
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    Log::Claude {
        transcript: format!("{config}/projects/{slug}/{sid}.jsonl"),
    }
}

/// Сессии Codex с каталогом `home` (путь внутри контейнера с корнем `root`), чьи журналы
/// менялись с момента `since`.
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

/// Журналы сессий Codex (`<sessions>/ГГГГ/ММ/ДД/rollout-*.jsonl`), изменённые с `since`.
/// Смотрятся все дни: каталог назван по дню создания сессии, а продолжить можно и
/// давнюю.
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
    let end = turn_end_in(&tail, from > 0, turn, &Local);
    if let Ok(mut seen) = SEEN.lock() {
        seen.retain(|(path, _), _| path != rollout);
        seen.insert(key, (len, end.clone()));
    }
    end
}

/// [`codex_turn_end`] over `tail`, the end of a rollout; `cut` when it does not start at
/// the start of the rollout, so its first line is only a part of one. `zone` is the
/// local time zone here ([`failure_reset`]).
fn turn_end_in<Tz: TimeZone>(tail: &[u8], cut: bool, turn: &str, zone: &Tz) -> Option<TurnEnd>
where
    Tz::Offset: std::fmt::Display,
{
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
                let reset = failure_reset(&limits, &message, failed_at, zone);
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
/// of tokens before it (`limits`) may show another reset for the same limit. So the
/// time of the counts ([`limit_spent_until`]) is taken when the message gives none,
/// or when it is the same minute: written as Codex writes it in `zone`, the local time
/// zone here, it reads as the words of the message ([`codex_time`]). That also holds
/// only when Codex wrote in the same time zone; otherwise the words stay as they are.
fn failure_reset<Tz: TimeZone>(
    limits: &HashMap<String, Limit>,
    message: &str,
    failed_at: Option<i64>,
    zone: &Tz,
) -> Option<Reset>
where
    Tz::Offset: std::fmt::Display,
{
    let counted = limit_spent_until(limits, message, failed_at);
    let Some(words) = retry_words(message) else {
        return counted.map(Reset::At);
    };
    match counted {
        Some(at) if codex_time(at, failed_at, zone).is_some_and(|time| time == words) => {
            Some(Reset::At(at))
        }
        _ => Some(Reset::Said(words)),
    }
}

/// Moment `at` (unix seconds) in time zone `zone` as Codex 0.175 writes the time to try
/// again in the message of a failure written at `failed_at` (`format_retry_timestamp`
/// in `codex-rs/protocol/src/error.rs`): "9:49 AM" on the day of the failure, otherwise
/// "Dec 10th, 2026 9:49 AM", which is also used when that day is not known.
fn codex_time<Tz: TimeZone>(at: i64, failed_at: Option<i64>, zone: &Tz) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    let local = |time: i64| DateTime::from_timestamp(time, 0).map(|time| time.with_timezone(zone));
    let reset = local(at)?;
    let same_day = failed_at
        .and_then(local)
        .is_some_and(|failed| failed.date_naive() == reset.date_naive());
    if same_day {
        return Some(reset.format("%-I:%M %p").to_string());
    }
    let suffix = match reset.day() {
        11..=13 => "th",
        day => match day % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        },
    };
    Some(
        reset
            .format(&format!("%b %-d{suffix}, %Y %-I:%M %p"))
            .to_string(),
    )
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

/// Время изменения файла, unix-секунды.
fn modified(path: &Path) -> Option<i64> {
    let time = fs::metadata(path).ok()?.modified().ok()?;
    i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}

/// Первая строка журнала Codex: номер и каталог сессии.
#[derive(Clone, Debug)]
struct Meta {
    sid: String,
    cwd: String,
}

/// Номер и каталог сессии Codex из первой строки журнала. `None` — не журнал сессии или
/// служебный поток (проверка Guardian, субагент): у них источник — объект, у сессий
/// человека — строка (`vscode`, `cli`).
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
    // Первая строка ещё не дописана: сессия только создаётся, посмотрим в следующий раз.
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

/// Дочерний агент Codex: первая строка его журнала.
#[derive(Clone, Debug)]
struct Child {
    id: String,
    parent: String,
    name: String,
    task: String,
    started: i64,
}

/// Дочерние агенты сессий Codex `parents` (номер сессии → начало её хода) по
/// журналам в каталоге `sessions`. Первая строка журнала агента ссылается на родительскую
/// сессию: `source.subagent.thread_spawn.parent_thread_id`. Служебные потоки Codex
/// (проверки Guardian) агентами сессии не считаются. Агент работает, пока в его журнале
/// идёт ход и журнал менялся не дольше `stale` секунд назад.
pub(crate) fn codex_children(
    sessions: &Path,
    parents: &HashMap<String, i64>,
    now: i64,
    stale: i64,
) -> HashMap<String, Vec<SubAgent>> {
    let mut out: HashMap<String, Vec<SubAgent>> = HashMap::new();
    // Работающий агент мог начаться и до нынешнего хода родителя: смотрим и всё окно,
    // в котором он ещё может считаться работающим.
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

/// Дочерний агент Codex по первой строке журнала; `None` — журнал не дочернего агента.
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
    // Первая строка ещё не дописана: посмотрим в следующий раз.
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
        // Путь агента в дереве: `/root` — сама сессия, `/root/errors` — агент «errors».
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

/// Идёт ли ход в сессии Codex: последнее из `task_started`, `task_complete`,
/// `turn_aborted` в журнале. Пока журнал не менялся, ответ берётся из памяти.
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
    // Слова могут встретиться и в тексте сообщения: событием считается только тип.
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

/// Состояние сессии Codex по последнему событию хода; `whole` — журнал прочитан целиком.
fn turn_state(last: Option<&str>, whole: bool) -> State {
    match last {
        Some("task_started") => State::Busy,
        Some(_) => State::Idle,
        // Хвост журнала без смены хода: ход идёт так долго, что журнал вырос дальше
        // прочитанного. Журнал без единого хода — сессия только открыта.
        None if !whole => State::Busy,
        None => State::Idle,
    }
}

/// Тип события Codex в строке журнала (`event_msg` с `payload.type`).
fn event_kind(line: &str) -> Option<String> {
    let record: Value = serde_json::from_str(line).ok()?;
    if record.get("type")? != "event_msg" {
        return None;
    }
    Some(record.get("payload")?.get("type")?.as_str()?.to_string())
}

/// Строки из последних `bytes` байт файла, без первой неполной; и прочитан ли файл
/// целиком.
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
    /// Промпт, ответ, название и задача сессии из того, что пишет агент.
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
    /// Промпт, ответ и название сессии; `read` отдаёт строки из конца файла контейнера,
    /// не больше заданного числа байт.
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

/// Последний промпт, последний ответ и название из строк транскрипта Claude Code:
/// записи `last-prompt`, `assistant` и `ai-title`.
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

/// Последний промпт и последний ответ из строк журнала Codex, название — из строк списка
/// его сессий.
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
            // Сообщения от имени человека, которые подставляет сам Codex (окружение,
            // AGENTS.md), начинаются с разметки — их пропускаем.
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

/// Непустое строковое поле одной строкой.
fn text_field(record: &Value, key: &str) -> Option<String> {
    record
        .get(key)
        .and_then(Value::as_str)
        .map(oneline)
        .filter(|text| !text.is_empty())
}

/// Текст сообщения: строка или текстовые части списка.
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

/// Применяет взгляд в контейнеры к хранилищу: перемены записывает как события хуков,
/// сессии, которых больше нет, закрывает. Возвращает, сколько записей изменилось.
pub fn apply(store: &Store, settings: &Settings, look: &Look, now: i64) -> usize {
    // Одна сессия в двух процессах (окно VS Code открыли заново) учитывается раз.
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

/// Какое событие хука означает перемену от записи `old` к состоянию `state`.
/// `None` — перемены нет.
fn action_for(old: Option<&Session>, state: &State) -> Option<Action> {
    let Some(old) = old else {
        return Some(match state {
            State::Busy => Action::Prompt,
            State::Waiting(_) => Action::Notice,
            State::Idle => Action::Start,
        });
    };
    match state {
        // Ожидание кончилось — ход идёт дальше; иначе это новый ход.
        State::Busy => match old.status {
            Status::Working if !old.ended => None,
            Status::Waiting | Status::Working => Some(Action::Tool),
            _ => Some(Action::Prompt),
        },
        State::Waiting(_) => (old.status != Status::Waiting || old.ended).then_some(Action::Notice),
        State::Idle => match old.status {
            Status::Working | Status::Waiting => Some(Action::Stop),
            // Сессию открыли снова (окно перезагрузили): она снова на виду.
            _ => old.ended.then_some(Action::Start),
        },
    }
}

/// Данные события, как их прислал бы хук.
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

/// Чего ждёт агент, для колонки «ЧТО».
fn waiting_detail(reason: &str) -> String {
    match reason {
        "permission prompt" | "" => tr!("permission", "разрешение", "дозвіл"),
        "input needed" => tr!("needs an answer", "нужен ответ", "потрібна відповідь"),
        "dialog open" => tr!("dialog open", "открыт диалог", "відкрито діалог"),
        other => other.to_string(),
    }
}

/// Где идёт сессия: контейнер по первым восьми знакам идентификатора.
fn place(container: &str) -> String {
    let id = container.get(..8).unwrap_or(container);
    tr!("container {id}", "контейнер {id}", "контейнер {id}")
}

/// Записывает перемену в сессии `seen`, если она есть.
fn update(store: &Store, settings: &Settings, seen: &Seen, now: i64) -> Result<bool> {
    let file = store.session_file(seen.agent, &seen.sid);
    let before = store::read_session(&file);
    // Сессию уже ведут хуки (у контейнера общий с хостом каталог состояния): не вмешиваемся.
    if before.as_ref().is_some_and(|old| old.container.is_none()) {
        return Ok(false);
    }
    let Some(planned) = action_for(before.as_ref(), &seen.state) else {
        return touch(store, &file, before.as_ref(), seen, now);
    };
    // Транскрипт и git читаем до блокировки: это самое долгое.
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
        notify_min_sec: settings.int("DISP_NOTIFY_MIN_SEC", 120),
        auto_ok_on_exit: false,
        agent_title: details.title.clone(),
        process: None,
        // Транскрипт лежит внутри контейнера: передачу в фон там не отслеживаем.
        transcript: String::new(),
        waiting_agents: 0,
    };
    let lock = store.lock();
    // Перемену мог уже записать другой процесс: значок и панель смотрят независимо.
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

/// Работающей сессии обновляет время раз в `TOUCH_SEC`: агент занят, хотя перемен нет.
/// Сессия Codex живёт, пока пишется её журнал: время берётся по нему, и сессия, чей
/// агент пропал, со временем становится молчащей, а не работает вечно.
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
    let _lock = store.lock();
    let Some(mut session) = store::read_session(file).filter(stale) else {
        return Ok(false);
    };
    session.updated = alive;
    store::write_session(file, &session)?;
    Ok(true)
}

/// Закрывает сессию из контейнера, которой больше не видно: процесс агента завершился
/// или контейнер остановлен.
fn end(store: &Store, settings: &Settings, file: &Path, now: i64) -> Result<bool> {
    let lock = store.lock();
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
