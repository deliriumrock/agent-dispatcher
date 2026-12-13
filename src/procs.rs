//! What is really up with a session that has been silent for long: whether the agent runs a
//! command and whether the agent itself is alive. The answer comes from `/proc`.
//!
//! The agent sends an event for every tool call, but a long command (a build, tests in a
//! container) gives no events. The time of the last event alone cannot tell a long command
//! from a hung agent or from an agent that was closed without an end event. The processes
//! tell them apart:
//!
//! - a Claude Code command is a shell that `claude` itself started; its environment has
//!   `CLAUDE_CODE_SESSION_ID` and `CLAUDE_PID`. MCP servers get the same variable, but they
//!   are not shells;
//! - Codex commands are started not by the session window but by the shared background
//!   process `codex app-server` through its sandbox; a command can be tied to a session
//!   only by `CODEX_THREAD_ID` in its environment;
//! - whether Claude Code is alive is told by the process the hook recorded in the session
//!   (`Session::process`); whether Codex is alive, by the process of its window with the
//!   same working directory.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use crate::detect::{self, base_name};
use crate::model::{AgentProcess, Session};
use crate::text;

/// How many seconds to trust the previous check. A walk over `/proc` takes milliseconds, but
/// the panel rereads the sessions every second; a silent session does not change in half a
/// minute.
const CACHE_SEC: i64 = 30;

/// Shells: an agent command runs in one of them.
const SHELLS: [&str; 7] = ["sh", "bash", "zsh", "dash", "fish", "ksh", "mksh"];

/// Codex sandbox wrappers: the processes between the Codex background process and the
/// command itself. The names are cut to 15 bytes, as in `/proc/<pid>/stat`.
const CODEX_WRAPPERS: [&str; 3] = ["codex", "codex-linux-san", "bwrap"];

/// What a silent session is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    /// A command is running: its text and when it was started, in unix seconds.
    Command {
        /// The command as one line.
        text: String,
        /// The start time.
        since: i64,
    },
    /// The agent process is gone.
    Gone,
    /// The agent is alive, but it runs no commands.
    Stuck,
    /// There is no way to check: the agent process is unknown.
    Unknown,
}

/// What the silent sessions are doing. A result is kept for `CACHE_SEC` seconds for the same
/// session with the same time of the last event; `/proc` is walked only if one of the
/// sessions has no fresh result.
pub fn activities(sessions: &[&Session], now: i64) -> Vec<Activity> {
    static CACHE: LazyLock<Mutex<HashMap<String, (i64, Activity)>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let key_of = |s: &Session| format!("{}-{}-{}", s.agent, s.session_id, s.updated);
    // A poisoned lock only means that another thread crashed in the middle of a write: the
    // cache is then simply not used.
    let mut cache = CACHE.lock().ok();
    if let Some(cache) = cache.as_mut() {
        cache.retain(|_, (at, _)| (now - *at).abs() < CACHE_SEC);
    }
    let mut procs: Option<Procs> = None;
    sessions
        .iter()
        .map(|&session| {
            let key = key_of(session);
            if let Some((_, known)) = cache.as_ref().and_then(|cache| cache.get(&key)) {
                return known.clone();
            }
            let activity = procs.get_or_insert_with(Procs::scan).activity(session);
            if let Some(cache) = cache.as_mut() {
                cache.insert(key, (now, activity.clone()));
            }
            activity
        })
        .collect()
}

/// The process of the agent that started the hook, if the hook came from Claude Code of this
/// very session.
///
/// Claude Code passes `CLAUDE_PID` and `CLAUDE_CODE_SESSION_ID` to the hook. The session
/// number is checked: a hook started by hand or from tests inside another Claude Code
/// session would inherit a process that is not its own.
pub fn claude_process(sid: &str) -> Option<AgentProcess> {
    claude_process_from(
        Path::new("/proc"),
        sid,
        std::env::var("CLAUDE_CODE_SESSION_ID").ok().as_deref(),
        std::env::var("CLAUDE_PID").ok().as_deref(),
    )
}

fn claude_process_from(
    proc: &Path,
    sid: &str,
    env_sid: Option<&str>,
    env_pid: Option<&str>,
) -> Option<AgentProcess> {
    if sid.is_empty() || env_sid != Some(sid) {
        return None;
    }
    let pid: u32 = env_pid?.trim().parse().ok()?;
    let stat = read_stat(proc, pid)?;
    Some(AgentProcess {
        pid,
        start: stat.start,
    })
}

/// The Antigravity CLI process that ran the hook. agy runs a hook command with `sh -c`,
/// so the agent is the parent of the shell that started this program; a level or two
/// more is allowed for a wrapper. `None` when no `agy` is among them: the hook was run
/// by hand or by the Antigravity app.
pub fn agy_process() -> Option<AgentProcess> {
    agy_process_from(Path::new("/proc"), std::os::unix::process::parent_id())
}

/// Whether the agent process is gone: no process with its number and start time.
/// `false` where `/proc` cannot tell (macOS).
pub fn gone(process: AgentProcess) -> bool {
    gone_in(Path::new("/proc"), process)
}

fn gone_in(proc: &Path, process: AgentProcess) -> bool {
    proc.join("stat").exists()
        && read_stat(proc, process.pid).is_none_or(|stat| stat.start != process.start)
}

/// Whether the recorded process is what its terminal shows now: it runs, and its
/// process group is the foreground group of its controlling terminal. `Some(false)` for
/// a process that is gone, stopped (Ctrl+Z) or in the background; `None` where this
/// cannot be told: no `/proc` (macOS), or a process without a controlling terminal.
pub fn in_front(process: AgentProcess) -> Option<bool> {
    in_front_in(Path::new("/proc"), process)
}

fn in_front_in(proc: &Path, process: AgentProcess) -> Option<bool> {
    if !proc.join("stat").exists() {
        return None;
    }
    let Ok(stat) = fs::read_to_string(proc.join(process.pid.to_string()).join("stat")) else {
        return Some(false);
    };
    let fields: Vec<&str> = stat
        .get(stat.rfind(')')? + 1..)?
        .split_whitespace()
        .collect();
    // After the name: state (field 3), …, process group (5), terminal (7), its foreground
    // group (8), …, start time (22).
    let number = |index: usize| {
        fields
            .get(index)
            .and_then(|field| field.parse::<i64>().ok())
    };
    let start = fields.get(19).and_then(|field| field.parse::<u64>().ok());
    if start != Some(process.start) || matches!(fields.first(), Some(&("T" | "t" | "Z" | "X"))) {
        return Some(false);
    }
    let (group, terminal, front) = (number(2)?, number(4)?, number(5)?);
    if terminal == 0 || front <= 0 {
        return None;
    }
    Some(group == front)
}

fn agy_process_from(proc: &Path, parent: u32) -> Option<AgentProcess> {
    let mut pid = parent;
    for _ in 0..4 {
        let stat = read_stat(proc, pid)?;
        if stat.comm == "agy" {
            return Some(AgentProcess {
                pid,
                start: stat.start,
            });
        }
        pid = stat.ppid;
    }
    None
}

/// A process from `/proc/<pid>/stat`.
#[derive(Clone, Debug)]
pub(crate) struct Proc {
    /// The process number.
    pub(crate) pid: u32,
    /// The number of the parent.
    pub(crate) ppid: u32,
    /// The program name, cut by the kernel to 15 bytes.
    pub(crate) comm: String,
    /// The start time in ticks since system boot.
    pub(crate) start: u64,
}

/// A snapshot of the system processes.
pub struct Procs {
    root: PathBuf,
    list: Vec<Proc>,
    by_pid: HashMap<u32, usize>,
    /// The system boot time, unix seconds.
    boot: i64,
    /// Ticks per second.
    ticks: u64,
    /// The time since boot when the snapshot was taken (`/proc/uptime`) and the unix time
    /// at that moment, both in milliseconds: together they turn the start of a process
    /// into unix time to the tick. `None` without `/proc/uptime`.
    clock: Option<(i64, i64)>,
}

impl Procs {
    /// A snapshot of the real `/proc`.
    pub fn scan() -> Self {
        Self::scan_in(Path::new("/proc"), rustix::param::clock_ticks_per_second())
    }

    /// A snapshot of `/proc` in the directory `root`; `ticks` is ticks per second.
    pub(crate) fn scan_in(root: &Path, ticks: u64) -> Self {
        let list: Vec<Proc> = fs::read_dir(root)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
                    .filter_map(|pid| read_stat(root, pid))
                    .collect()
            })
            .unwrap_or_default();
        let by_pid = list
            .iter()
            .enumerate()
            .map(|(index, proc)| (proc.pid, index))
            .collect();
        let boot = fs::read_to_string(root.join("stat"))
            .ok()
            .and_then(|stat| {
                stat.lines()
                    .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
            })
            .unwrap_or(0);
        let clock = fs::read_to_string(root.join("uptime"))
            .ok()
            .and_then(|uptime| uptime.split_whitespace().next()?.parse::<f64>().ok())
            .filter(|secs| secs.is_finite())
            .map(|secs| ((secs * 1000.0).round() as i64, unix_ms()));
        Procs {
            root: root.to_path_buf(),
            list,
            by_pid,
            boot,
            ticks: ticks.max(1),
            clock,
        }
    }

    /// What the session is doing, if it is taken as silent.
    pub fn activity(&self, session: &Session) -> Activity {
        // The snapshot is empty when there is no `/proc` (macOS): a missing process means
        // nothing there. The observer (`crate::observe`) tracks a session in a container:
        // the container's process numbers mean nothing here, and the observer checks by
        // itself whether the agent is alive.
        if self.list.is_empty() || session.container.is_some() {
            return Activity::Unknown;
        }
        let sid = session.session_id.as_str();
        match session.agent.as_str() {
            "claude" => self.claude_command(sid).unwrap_or(match session.process {
                Some(process) if self.alive(process) => Activity::Stuck,
                Some(_) => Activity::Gone,
                None => Activity::Unknown,
            }),
            "codex" => self
                .codex_command(sid)
                .unwrap_or_else(|| self.codex_window(session)),
            // An agy that is alive yet silent may run a command or wait for a permission
            // answer: agy reports neither, so only its end is known.
            crate::antigravity::AGENT => match session.process {
                Some(process) if !self.alive(process) => Activity::Gone,
                _ => Activity::Unknown,
            },
            _ => Activity::Unknown,
        }
    }

    /// Whether the process is alive: the same number and the same start time.
    fn alive(&self, process: AgentProcess) -> bool {
        self.get(process.pid)
            .is_some_and(|proc| proc.start == process.start)
    }

    /// The latest command of a Claude Code session: a shell the agent itself started.
    fn claude_command(&self, sid: &str) -> Option<Activity> {
        self.claude_shells(sid)
            .max_by_key(|proc| proc.start)
            .map(|proc| self.command(proc))
    }

    /// The shells that Claude Code session `sid` started itself: their environment names
    /// the session, and the agent as their parent (`CLAUDE_PID`).
    fn claude_shells<'a>(&'a self, sid: &'a str) -> impl Iterator<Item = &'a Proc> + 'a {
        self.list
            .iter()
            .filter(|proc| SHELLS.contains(&proc.comm.as_str()))
            .filter(move |proc| {
                let env = self.environ(proc.pid);
                env.get("CLAUDE_CODE_SESSION_ID").map(String::as_str) == Some(sid)
                    && env
                        .get("CLAUDE_PID")
                        .and_then(|pid| pid.parse::<u32>().ok())
                        == Some(proc.ppid)
            })
    }

    /// Whether Claude Code session `sid` started the Bash command with the digest `digest`
    /// ([`command_digest`]) after `since`, unix milliseconds, and it still runs: a shell of
    /// the session ([`Self::claude_shells`]) that loads the snapshot of the settings first
    /// and runs that very command with `eval` ([`claude_eval`]). Claude Code runs its
    /// hooks in shells with the same environment, but without the snapshot, and its other
    /// commands have other text. `false` without `/proc` or `/proc/uptime`.
    pub fn claude_command_after(&self, sid: &str, since: i64, digest: &str) -> bool {
        self.claude_shells(sid)
            .filter(|proc| {
                claude_eval(&self.cmdline(proc.pid))
                    .is_some_and(|command| command_digest(&command) == digest)
            })
            .filter_map(|proc| self.unix_start_ms(proc))
            .any(|started| started > since)
    }

    /// The latest command of a Codex session: the first process under the sandbox wrappers
    /// that has the number of this session in its environment.
    fn codex_command(&self, sid: &str) -> Option<Activity> {
        self.list
            .iter()
            .filter(|proc| !CODEX_WRAPPERS.contains(&proc.comm.as_str()))
            .filter(|proc| {
                self.get(proc.ppid)
                    .is_some_and(|parent| CODEX_WRAPPERS.contains(&parent.comm.as_str()))
            })
            .filter(|proc| {
                self.environ(proc.pid)
                    .get("CODEX_THREAD_ID")
                    .map(String::as_str)
                    == Some(sid)
            })
            .max_by_key(|proc| proc.start)
            .map(|proc| self.command(proc))
    }

    /// Whether the Codex of this session is alive: a process of its window, not the shared
    /// background process and not the server of the VS Code extension, in the directory
    /// the session works in or in the one Codex was started in (`Session::root`). The
    /// window keeps the directory it was started in, while the hooks name the one the
    /// agent works in, such as a fresh clone for a review: either one will do. Several
    /// panes may run Codex in one directory, so the window of a session in zellij must
    /// also be in its pane, by the environment of the window. Only in zellij does no
    /// window mean that Codex is closed: a session elsewhere may have no window at all.
    fn codex_window(&self, session: &Session) -> Activity {
        let dirs: Vec<&Path> = std::iter::once(session.cwd.as_str())
            .chain(session.root.as_deref())
            .filter(|dir| !dir.is_empty())
            .map(Path::new)
            .collect();
        let zellij = session.place.starts_with("zellij:");
        let window = self.list.iter().any(|proc| {
            let args = self.cmdline(proc.pid);
            detect::is_codex(&args)
                && !args
                    .iter()
                    .any(|arg| arg == "app-server" || arg == "exec-server")
                && fs::read_link(self.dir(proc.pid).join("cwd"))
                    .ok()
                    .is_some_and(|cwd| dirs.contains(&cwd.as_path()))
                && (!zellij || self.place_of(proc.pid) == session.place)
        });
        if window {
            Activity::Stuck
        } else if session.place.starts_with("zellij:") {
            Activity::Gone
        } else {
            Activity::Unknown
        }
    }

    /// Where process `pid` runs, by its environment: the place a hook in it would record.
    fn place_of(&self, pid: u32) -> String {
        let env = self.environ(pid);
        detect::place_from(&|key: &str| env.get(key).filter(|value| !value.is_empty()).cloned())
    }

    /// The command to show: its text and start time.
    fn command(&self, proc: &Proc) -> Activity {
        Activity::Command {
            text: command_text(&self.cmdline(proc.pid)),
            since: self.unix_start(proc),
        }
    }

    /// The processes of the snapshot.
    pub(crate) fn list(&self) -> &[Proc] {
        &self.list
    }

    /// The start time of a process in unix seconds.
    pub(crate) fn unix_start(&self, proc: &Proc) -> i64 {
        self.boot + i64::try_from(proc.start / self.ticks).unwrap_or(0)
    }

    /// The start time of a process in unix milliseconds, to the tick: its start since
    /// boot, against the time since boot and the unix time taken with the snapshot. The
    /// boot time of `/proc/stat` is in whole seconds, too coarse for this.
    fn unix_start_ms(&self, proc: &Proc) -> Option<i64> {
        let (uptime, unix) = self.clock?;
        let start = i64::try_from(proc.start.saturating_mul(1000) / self.ticks).ok()?;
        Some(unix - (uptime - start))
    }

    fn get(&self, pid: u32) -> Option<&Proc> {
        self.by_pid
            .get(&pid)
            .and_then(|index| self.list.get(*index))
    }

    /// The directory of the process in `/proc`.
    pub(crate) fn dir(&self, pid: u32) -> PathBuf {
        self.root.join(pid.to_string())
    }

    fn cmdline(&self, pid: u32) -> Vec<String> {
        detect::cmdline(&self.root, pid)
    }

    /// The environment of the process; empty if it cannot be read (someone else's process).
    pub(crate) fn environ(&self, pid: u32) -> HashMap<String, String> {
        fs::read(self.dir(pid).join("environ"))
            .map(|bytes| {
                bytes
                    .split(|byte| *byte == 0)
                    .filter_map(|item| {
                        let text = String::from_utf8_lossy(item);
                        let (key, value) = text.split_once('=')?;
                        Some((key.to_string(), value.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The parent number, the name and the start time from `/proc/<pid>/stat`.
fn read_stat(root: &Path, pid: u32) -> Option<Proc> {
    let stat = fs::read_to_string(root.join(pid.to_string()).join("stat")).ok()?;
    // The name in parentheses may contain spaces and parentheses: count the fields after the
    // last ")".
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_string();
    let fields: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
    // After the name: state (field 3), parent (4), …, start time (22).
    Some(Proc {
        pid,
        ppid: fields.get(1)?.parse().ok()?,
        comm,
        start: fields
            .get(19)
            .and_then(|start| start.parse().ok())
            .unwrap_or(0),
    })
}

/// The script a shell runs (`zsh -c 'script'`); `None` for another program.
fn shell_script(args: &[String]) -> Option<&String> {
    args.first()
        .filter(|program| SHELLS.contains(&base_name(program).as_str()))
        .and_then(|_| {
            let flag = args.iter().position(|arg| {
                arg.starts_with('-') && !arg.starts_with("--") && arg.ends_with('c')
            })?;
            args.get(flag + 1)
        })
}

/// The command that `args` runs if it is the shell in which Claude Code runs a Bash
/// command: one that loads the snapshot of the settings (`…/shell-snapshots/snapshot-…`),
/// then runs the command word for word with `… && eval '…'`. That `eval` is the only
/// unquoted one that starts a command at the top level of the script (Claude Code quotes
/// the one before it, `'eval'`), and it takes one word, read whole ([`shell_tokens`]): an
/// `eval` in the text of the command is part of that word. `None` for another program,
/// and for a script that does not read so for sure, which leaves the request to its hook.
fn claude_eval(args: &[String]) -> Option<String> {
    let script =
        shell_script(args).filter(|script| script.contains("/shell-snapshots/snapshot-"))?;
    let tokens = shell_tokens(script)?;
    let starts = |at: usize| at == 0 || matches!(tokens[at - 1], Token::Op(_));
    let evals: Vec<usize> = (0..tokens.len())
        .filter(|&at| starts(at))
        .filter(|&at| matches!(&tokens[at], Token::Word { text, quoted: false } if text == "eval"))
        .collect();
    let [at] = evals[..] else {
        return None;
    };
    match (tokens.get(at + 1), tokens.get(at + 2)) {
        (Some(Token::Word { text, .. }), None | Some(Token::Op(_))) => Some(text.clone()),
        _ => None,
    }
}

/// A token of a shell script at its top level ([`shell_tokens`]).
#[derive(Debug, PartialEq)]
enum Token {
    /// A word with its quotes resolved; `quoted` when any of it was quoted or escaped.
    Word { text: String, quoted: bool },
    /// An operator character: `&`, `|`, `;`, `<`, `>`, `(`, `)`, or a line break.
    Op(char),
}

/// Splits a shell script into words and operators at its top level, the way the shell
/// reads the quoting Claude Code uses: single quotes, double quotes with their escapes,
/// backslashes, comments. `None` for a script it cannot read for sure: a quote left open,
/// a backslash at the end, or a command substitution or a `${…}` expansion outside single
/// quotes, whose own quotes it would read wrong.
fn shell_tokens(script: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut word: Option<(String, bool)> = None;
    let mut chars = script.chars().peekable();
    let end = |word: &mut Option<(String, bool)>, tokens: &mut Vec<Token>| {
        if let Some((text, quoted)) = word.take() {
            tokens.push(Token::Word { text, quoted });
        }
    };
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' => end(&mut word, &mut tokens),
            '&' | '|' | ';' | '<' | '>' | '(' | ')' | '\n' => {
                end(&mut word, &mut tokens);
                tokens.push(Token::Op(ch));
            }
            '#' if word.is_none() => while chars.next_if(|next| *next != '\n').is_some() {},
            '\'' => {
                let (text, quoted) = word.get_or_insert_with(Default::default);
                *quoted = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        other => text.push(other),
                    }
                }
            }
            '"' => {
                let (text, quoted) = word.get_or_insert_with(Default::default);
                *quoted = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            '\n' => {}
                            escaped @ ('$' | '`' | '"' | '\\') => text.push(escaped),
                            other => {
                                text.push('\\');
                                text.push(other);
                            }
                        },
                        '`' => return None,
                        '$' if matches!(chars.peek(), Some('(' | '{')) => return None,
                        other => text.push(other),
                    }
                }
            }
            '\\' => match chars.next()? {
                '\n' => {}
                escaped => {
                    let (text, quoted) = word.get_or_insert_with(Default::default);
                    *quoted = true;
                    text.push(escaped);
                }
            },
            '`' => return None,
            '$' if matches!(chars.peek(), Some('(' | '{')) => return None,
            other => word.get_or_insert_with(Default::default).0.push(other),
        }
    }
    end(&mut word, &mut tokens);
    Some(tokens)
}

/// A digest of a Bash command, the same for the command in a permission request of Claude
/// Code (`tool_input.command`) and in the shell that runs it
/// ([`Procs::claude_command_after`]): the 64-bit FNV-1a hash of the command without the
/// white space around it, in hex. A record keeps the digest rather than the command,
/// which may hold a secret; the hash is fixed, so a record written by one build is read
/// the same by the next.
pub fn command_digest(command: &str) -> String {
    let hash = command
        .trim()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    format!("{hash:016x}")
}

/// The current unix time in milliseconds, by the clock of the system: process start
/// times are real, whatever time the tests set (`DISP_NOW`).
fn unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// The command as one line. For a shell (`zsh -c 'script'`), the script itself; for the
/// Claude Code shell, which first loads a settings snapshot, what comes after `eval`.
fn command_text(args: &[String]) -> String {
    let script = shell_script(args);
    let text = match script {
        Some(script) => script
            .find(" eval ")
            .map(|at| shell_word(&script[at + " eval ".len()..]))
            .filter(|command| !command.is_empty())
            .unwrap_or_else(|| script.clone()),
        None => args.join(" "),
    };
    text::clip(&text::oneline(&text), 80)
}

/// The first shell word with its quotes resolved: `'a'"'"'b' c` gives `a'b`.
fn shell_word(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.trim_start().chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' => out.extend(chars.by_ref().take_while(|ch| *ch != '\'')),
            '"' => {
                while let Some(ch) = chars.next() {
                    match ch {
                        '"' => break,
                        '\\' => out.extend(chars.next()),
                        other => out.push(other),
                    }
                }
            }
            '\\' => out.extend(chars.next()),
            ch if ch.is_whitespace() => break,
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakeproc::FakeProc;

    fn session(agent: &str, sid: &str, cwd: &str, place: &str) -> Session {
        Session {
            agent: agent.to_string(),
            session_id: sid.to_string(),
            cwd: cwd.to_string(),
            place: place.to_string(),
            ..Session::default()
        }
    }

    /// A Claude Code command as Bash starts it: the settings snapshot, then `eval`.
    const CLAUDE_SHELL: &str = "source /home/u/.claude/shell-snapshots/snapshot-zsh-1.sh \
        2>/dev/null || true && { \\builtin unalias -- 'which'; } >/dev/null 2>&1 || true \
        && eval 'cargo test 2>&1 | grep '\"'\"'result'\"'\"'' < /dev/null && pwd -P >| /tmp/claude-1-cwd";

    #[test]
    fn claude_command_is_a_shell_started_by_the_agent() {
        let proc = FakeProc::new("claude-cmd");
        let env = ["CLAUDE_CODE_SESSION_ID=s1", "CLAUDE_PID=100"];
        proc.add_at(100, 1, &["claude"], "/w", &[], 50);
        // An MCP server with the same variable is not a command.
        proc.add_at(
            110,
            100,
            &["uv", "tool", "uvx", "mcp-server"],
            "/w",
            &env,
            60,
        );
        proc.add_at(
            120,
            100,
            &["/usr/bin/zsh", "-c", CLAUDE_SHELL],
            "/w",
            &env,
            300,
        );
        // A shell of another session of the same agent.
        proc.add_at(
            130,
            100,
            &["/usr/bin/zsh", "-c", "sleep 1"],
            "/w",
            &["CLAUDE_CODE_SESSION_ID=s2", "CLAUDE_PID=100"],
            400,
        );
        let procs = Procs::scan_in(&proc.root, 100);
        let mut s = session("claude", "s1", "/w", "zellij:dev#4");
        s.process = Some(AgentProcess {
            pid: 100,
            start: 50,
        });
        assert_eq!(
            procs.activity(&s),
            Activity::Command {
                text: "cargo test 2>&1 | grep 'result'".to_string(),
                since: 1_000_003,
            }
        );
    }

    #[test]
    fn a_claude_command_started_after_a_moment_is_found_by_its_start() {
        let proc = FakeProc::new("claude-after");
        // 1000 s since boot; ticks are hundredths of a second.
        assert!(fs::write(proc.root.join("uptime"), "1000.00 3000.00\n").is_ok());
        let env = ["CLAUDE_CODE_SESSION_ID=s1", "CLAUDE_PID=100"];
        proc.add_at(100, 1, &["claude"], "/w", &[], 50);
        // Shells started after the moment that run no command: a hook, with the same
        // environment and an `eval` of its own but no snapshot, and one that writes the
        // snapshot.
        proc.add_at(
            110,
            100,
            &[
                "/bin/sh",
                "-c",
                "cd /w && eval \"$(disp hook-path)\" claude",
            ],
            "/w",
            &env,
            99_960,
        );
        proc.add_at(
            111,
            100,
            &[
                "/usr/bin/zsh",
                "-lc",
                "typeset -f > /home/u/.claude/shell-snapshots/snapshot-zsh-2.sh",
            ],
            "/w",
            &env,
            99_970,
        );
        // The command, started 2.5 s before the snapshot.
        proc.add_at(
            120,
            100,
            &["/usr/bin/zsh", "-c", CLAUDE_SHELL],
            "/w",
            &env,
            99_750,
        );
        // A shell inside the command inherits its environment, but `claude` did not
        // start it.
        proc.add_at(
            121,
            120,
            &["/usr/bin/zsh", "-c", CLAUDE_SHELL],
            "/w",
            &env,
            99_980,
        );
        // The same command line in another session, started later.
        proc.add_at(
            130,
            100,
            &["/usr/bin/zsh", "-c", CLAUDE_SHELL],
            "/w",
            &["CLAUDE_CODE_SESSION_ID=s2", "CLAUDE_PID=100"],
            99_950,
        );
        // Another command of the session, started later.
        let lint = CLAUDE_SHELL.replace("cargo test 2>&1 | grep '\"'\"'result'\"'\"'", "make lint");
        proc.add_at(140, 100, &["/usr/bin/zsh", "-c", &lint], "/w", &env, 99_990);
        let procs = Procs::scan_in(&proc.root, 100);
        let Some((uptime, unix)) = procs.clock else {
            panic!("no clock in the snapshot");
        };
        assert_eq!(uptime, 1_000_000);
        let cargo = command_digest("cargo test 2>&1 | grep 'result'");
        let started = unix - 2_500;
        assert!(procs.claude_command_after("s1", started - 1, &cargo));
        assert!(!procs.claude_command_after("s1", started, &cargo));
        // Only shells that run no command, a shell inside the command, another command
        // and the shell of another session are later.
        assert!(!procs.claude_command_after("s1", unix - 1_000, &cargo));
        let make = command_digest("make lint");
        assert!(procs.claude_command_after("s1", unix - 1_000, &make));
        assert!(procs.claude_command_after("s2", unix - 1_000, &cargo));
        // A command that no shell runs.
        let other = command_digest("cargo test");
        assert!(!procs.claude_command_after("s1", started - 1, &other));
        // Without /proc/uptime the start is not known to the millisecond.
        assert!(fs::remove_file(proc.root.join("uptime")).is_ok());
        let coarse = Procs::scan_in(&proc.root, 100);
        assert!(!coarse.claude_command_after("s1", 0, &cargo));
    }

    /// The script in which Claude Code 2.1 runs a Bash command, as seen live, with `CMD`
    /// for the command quoted for `eval`.
    const CLAUDE_WRAPPER: &str = concat!(
        r#"source /home/u/.claude/shell-snapshots/snapshot-zsh-1797158618947-e5yopq.sh "#,
        r#"2>/dev/null || true && \builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL "#,
        r#"NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true "#,
        r#"&& { \builtin unalias -- 'which'; \builtin unset -f -- 'which'; } >/dev/null "#,
        r#"2>&1 || true && { \builtin unalias -- 'unsetenv'; \builtin unset -f -- "#,
        r#"'unsetenv'; } >/dev/null 2>&1 || true && { 'eval' 'case "#,
        r#"":${LD_LIBRARY_PATH:-/}:" in *[:\;[:cntrl:]][!/]*) "#,
        r#"__cc_lib_rest="${LD_LIBRARY_PATH}:"; __cc_lib_kept=; __cc_lib_drop=; while :; "#,
        r#"do case "$__cc_lib_rest" in '"'"''"'"') break;; esac; "#,
        r#"__cc_lib_size=${#__cc_lib_rest}; "#,
        r#"__cc_lib_entry="${__cc_lib_rest%%[:;[:cntrl:]]*}"; "#,
        r#"__cc_lib_rest="${__cc_lib_rest#"$__cc_lib_entry"?}"; case $((${#__cc_lib_rest} "#,
        r#"< __cc_lib_size)) in 0*) __cc_lib_drop=1; break;; esac; case "$__cc_lib_entry" "#,
        r#"in "#,
        r#"/*|'"'"'$ORIGIN'"'"'|'"'"'$ORIGIN/'"'"'*|'"'"'${ORIGIN}'"'"'|'"'"'${ORIGIN}/'"'"'*) "#,
        r#"__cc_lib_kept="${__cc_lib_kept:+${__cc_lib_kept}:}$__cc_lib_entry";; *) "#,
        r#"__cc_lib_drop=1;; esac; done; case "$__cc_lib_drop" in '"'"''"'"') ;; *) ( "#,
        r#"LD_LIBRARY_PATH= ) 2>/dev/null && "#,
        r#"LD_LIBRARY_PATH="${__cc_lib_kept:-/dev/null/none}";; esac; unset -v "#,
        r#"__cc_lib_rest __cc_lib_kept __cc_lib_entry __cc_lib_size __cc_lib_drop;; esac' "#,
        r#"2>/dev/null || :; } && eval 'CMD' < /dev/null && pwd -P >| /tmp/claude-1-cwd"#,
    );

    /// The command line of the shell in which Claude Code runs `command`.
    fn wrapped(command: &str) -> Vec<String> {
        let script = CLAUDE_WRAPPER.replace("CMD", &command.replace('\'', "'\"'\"'"));
        vec!["/usr/bin/zsh".to_string(), "-c".to_string(), script]
    }

    #[test]
    fn the_command_claude_code_runs_is_read_word_for_word() {
        // A heredoc, quotes, `$` and backquotes stay as they are; the `'eval'` before the
        // command is quoted.
        let heredoc = "cat <<'EOF' >/dev/null\na 'b' \"$HOME\" `x` $(y)\nEOF";
        assert_eq!(claude_eval(&wrapped(heredoc)).as_deref(), Some(heredoc));
        // An `eval` in the text of the command is part of it (the review of PR #43).
        let tutorial = "printf 'Example: eval \"printf ready\" in a tutorial\\n'; sleep 300";
        assert_eq!(claude_eval(&wrapped(tutorial)).as_deref(), Some(tutorial));
        let nested = "eval \"printf ready\"";
        assert_eq!(claude_eval(&wrapped(nested)).as_deref(), Some(nested));
        // Without the snapshot, a hook say, or not a shell.
        let mut hook = wrapped("make");
        hook[2] = hook[2].replace("shell-snapshots", "x");
        assert_eq!(claude_eval(&hook), None);
        let mut tool = wrapped("make");
        tool[0] = "eval".to_string();
        assert_eq!(claude_eval(&tool), None);
        // Scripts not read for sure: a second unquoted `eval` that starts a command, an
        // `eval` of two words, a quote left open, a substitution outside single quotes.
        let shell = |tail: &str| {
            let script = format!("source /h/.claude/shell-snapshots/snapshot-zsh-1.sh {tail}");
            vec!["zsh".to_string(), "-c".to_string(), script]
        };
        assert_eq!(
            claude_eval(&shell("&& eval 'make'")).as_deref(),
            Some("make")
        );
        assert_eq!(
            claude_eval(&shell("&& echo eval x && eval 'make'")).as_deref(),
            Some("make")
        );
        assert_eq!(
            claude_eval(&shell("&& 'eval' 'a' && eval 'make'")).as_deref(),
            Some("make")
        );
        assert_eq!(claude_eval(&shell("&& eval 'a' && eval 'make'")), None);
        assert_eq!(claude_eval(&shell("&& eval 'make' x")), None);
        assert_eq!(claude_eval(&shell("&& eval 'make")), None);
        assert_eq!(claude_eval(&shell("$(x) && eval 'make'")), None);
        assert_eq!(claude_eval(&shell("&& eval")), None);
        // FNV-1a, fixed; the white space around the command does not count.
        assert_eq!(command_digest(""), "cbf29ce484222325");
        assert_eq!(command_digest("a"), "af63dc4c8601ec8c");
        assert_eq!(command_digest(" a\n"), command_digest("a"));
        assert_ne!(command_digest("a b"), command_digest("ab"));
    }

    #[test]
    fn agy_is_found_above_the_hook_shell_and_only_its_end_is_known() {
        let proc = FakeProc::new("agy");
        proc.add_at(100, 1, &["/home/u/.local/bin/agy"], "/w", &[], 50);
        proc.add_at(
            110,
            100,
            &["sh", "-c", "disp hook agy || true"],
            "/w",
            &[],
            60,
        );
        proc.add_at(200, 1, &["zsh"], "/w", &[], 70);
        assert_eq!(
            agy_process_from(&proc.root, 110),
            Some(AgentProcess {
                pid: 100,
                start: 50,
            })
        );
        assert_eq!(agy_process_from(&proc.root, 200), None);

        let alive = AgentProcess {
            pid: 100,
            start: 50,
        };
        assert!(!gone_in(&proc.root, alive));
        // In front of its terminal: its group is the foreground group of terminal 34816.
        let front = |pid: u32, state: &str, group: i64, terminal: i64, foreground: i64| {
            let stat = format!(
                "{pid} (agy) {state} 1 {group} {group} {terminal} {foreground} 0 0 0 0 0 0 0 0 0 0 0 0 0 50 0\n"
            );
            assert!(fs::create_dir_all(proc.root.join(pid.to_string())).is_ok());
            assert!(fs::write(proc.root.join(pid.to_string()).join("stat"), stat).is_ok());
            in_front_in(&proc.root, AgentProcess { pid, start: 50 })
        };
        assert_eq!(front(401, "S", 401, 34816, 401), Some(true));
        assert_eq!(front(402, "S", 402, 34816, 999), Some(false));
        assert_eq!(front(403, "T", 403, 34816, 403), Some(false));
        assert_eq!(front(404, "S", 404, 0, -1), None);
        assert_eq!(
            in_front_in(
                &proc.root,
                AgentProcess {
                    pid: 405,
                    start: 50
                }
            ),
            Some(false)
        );
        assert_eq!(
            in_front_in(
                &proc.root,
                AgentProcess {
                    pid: 401,
                    start: 49
                }
            ),
            Some(false)
        );
        assert!(gone_in(&proc.root, AgentProcess { start: 49, ..alive }));
        assert!(gone_in(&proc.root, AgentProcess { pid: 300, ..alive }));
        assert!(!gone_in(
            &proc.root.join("none"),
            AgentProcess { pid: 300, ..alive }
        ));

        let procs = Procs::scan_in(&proc.root, 100);
        let mut s = session("agy", "c1", "/w", "zellij:dev#1");
        assert_eq!(procs.activity(&s), Activity::Unknown);
        s.process = Some(AgentProcess {
            pid: 100,
            start: 50,
        });
        assert_eq!(procs.activity(&s), Activity::Unknown);
        s.process = Some(AgentProcess {
            pid: 100,
            start: 49,
        });
        assert_eq!(procs.activity(&s), Activity::Gone);
    }

    #[test]
    fn claude_without_commands_is_stuck_or_gone() {
        let proc = FakeProc::new("claude-alive");
        proc.add_at(100, 1, &["claude"], "/w", &[], 50);
        proc.add_at(
            110,
            100,
            &["uv", "mcp-server"],
            "/w",
            &["CLAUDE_CODE_SESSION_ID=s1"],
            60,
        );
        let procs = Procs::scan_in(&proc.root, 100);
        let mut s = session("claude", "s1", "/w", "zellij:dev#4");
        assert_eq!(procs.activity(&s), Activity::Unknown);
        s.process = Some(AgentProcess {
            pid: 100,
            start: 50,
        });
        assert_eq!(procs.activity(&s), Activity::Stuck);
        // The same number, but another process: the former agent is gone.
        s.process = Some(AgentProcess {
            pid: 100,
            start: 49,
        });
        assert_eq!(procs.activity(&s), Activity::Gone);
        s.process = Some(AgentProcess {
            pid: 999,
            start: 50,
        });
        assert_eq!(procs.activity(&s), Activity::Gone);
    }

    #[test]
    fn codex_command_runs_under_the_shared_daemon() {
        let proc = FakeProc::new("codex-cmd");
        let daemon = "/home/u/.codex/packages/app-server-daemon/bin/codex";
        let thread = ["CODEX_THREAD_ID=t1", "CODEX_SESSION_ID=t1"];
        proc.add(
            10,
            1,
            &[daemon, "app-server", "--listen", "unix://"],
            "/",
            &[],
        );
        proc.add(11, 10, &["uv", "mcp-server"], "/", &[]);
        proc.add(
            20,
            10,
            &[
                "/home/u/.codex/tmp/codex-linux-sandbox",
                "--sandbox-policy-cwd",
                "/w",
            ],
            "/w",
            &thread,
        );
        proc.add(21, 20, &["bwrap", "--as-pid-1"], "/w", &thread);
        proc.add(
            22,
            21,
            &["codex-linux-sandbox", "--command-cwd", "/w"],
            "/w",
            &thread,
        );
        proc.add_at(
            23,
            22,
            &["/usr/bin/zsh", "-c", "cd app && pytest -q"],
            "/w",
            &thread,
            500,
        );
        proc.add_at(
            24,
            23,
            &["python", "-m", "pytest", "-q"],
            "/w",
            &thread,
            510,
        );
        let procs = Procs::scan_in(&proc.root, 100);
        assert_eq!(
            procs.activity(&session("codex", "t1", "/w", "zellij:dev#3")),
            Activity::Command {
                text: "cd app && pytest -q".to_string(),
                since: 1_000_005,
            }
        );
    }

    #[test]
    fn codex_window_tells_stuck_from_gone() {
        let proc = FakeProc::new("codex-window");
        let tui = "/home/u/node_modules/@openai/codex-linux-x64/vendor/bin/codex";
        let daemon = "/home/u/.codex/packages/app-server-daemon/bin/codex";
        proc.add(10, 1, &[daemon, "app-server"], "/other", &[]);
        let dev3 = ["ZELLIJ=0", "ZELLIJ_SESSION_NAME=dev", "ZELLIJ_PANE_ID=3"];
        proc.add(20, 1, &[tui, "resume"], "/w", &dev3);
        proc.add(30, 1, &["/vscode/codex", "app-server"], "/vs", &[]);
        let procs = Procs::scan_in(&proc.root, 100);
        assert_eq!(
            procs.activity(&session("codex", "t1", "/w", "zellij:dev#3")),
            Activity::Stuck
        );
        // No window in this directory: in zellij this means that Codex is closed.
        assert_eq!(
            procs.activity(&session("codex", "t2", "/other", "zellij:dev#3")),
            Activity::Gone
        );
        // The agent works in a clone of its own, the window stays where Codex started.
        let mut review = session("codex", "t4", "/tmp/review", "zellij:dev#3");
        review.root = Some("/w".to_string());
        assert_eq!(procs.activity(&review), Activity::Stuck);
        // A window in the same directory, but in another pane, is not this session's.
        let mut beside = session("codex", "t5", "/tmp/review-2", "zellij:dev#7");
        beside.root = Some("/w".to_string());
        assert_eq!(procs.activity(&beside), Activity::Gone);
        assert_eq!(
            procs.activity(&session("codex", "t6", "/w", "zellij:dev#7")),
            Activity::Gone
        );
        // The server of the VS Code extension is not a window, and nothing can be judged by it.
        assert_eq!(
            procs.activity(&session("codex", "t3", "/vs", "vscode")),
            Activity::Unknown
        );
        assert_eq!(
            procs.activity(&session("gemini", "g1", "/w", "zellij:dev#1")),
            Activity::Unknown
        );
    }

    #[test]
    fn without_proc_nothing_is_known() {
        // This is how a system without `/proc` looks, macOS for example: no processes are
        // seen at all.
        let procs = Procs::scan_in(Path::new("/nonexistent/disp-proc"), 100);
        let mut claude = session("claude", "s1", "/w", "zellij:dev#4");
        claude.process = Some(AgentProcess {
            pid: 100,
            start: 50,
        });
        assert_eq!(procs.activity(&claude), Activity::Unknown);
        assert_eq!(
            procs.activity(&session("codex", "t1", "/w", "zellij:dev#3")),
            Activity::Unknown
        );
    }

    #[test]
    fn hook_takes_the_claude_process_of_its_own_session_only() {
        let proc = FakeProc::new("claude-hook");
        proc.add_at(100, 1, &["claude"], "/w", &[], 777);
        assert_eq!(
            claude_process_from(&proc.root, "s1", Some("s1"), Some("100")),
            Some(AgentProcess {
                pid: 100,
                start: 777
            })
        );
        assert_eq!(
            claude_process_from(&proc.root, "s1", Some("s2"), Some("100")),
            None
        );
        assert_eq!(
            claude_process_from(&proc.root, "s1", None, Some("100")),
            None
        );
        assert_eq!(
            claude_process_from(&proc.root, "s1", Some("s1"), Some("999")),
            None
        );
    }

    #[test]
    fn command_text_unwraps_shells() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(command_text(&args(&["sleep", "41"])), "sleep 41");
        assert_eq!(
            command_text(&args(&["/bin/bash", "-lc", "make\ntest"])),
            "make test"
        );
        assert_eq!(
            command_text(&args(&[
                "zsh",
                "-c",
                "x && eval \"echo \\\"hi\\\"\" < /dev/null"
            ])),
            "echo \"hi\""
        );
        assert_eq!(shell_word("'a'\"'\"'b' c"), "a'b");
    }

    #[test]
    fn a_script_is_split_at_its_top_level() {
        let word = |text: &str, quoted: bool| Token::Word {
            text: text.to_string(),
            quoted,
        };
        assert_eq!(
            shell_tokens("a\\ b \"c\\\"d\\x\\$\" 'e'\"f\"&&g # h\ni\\\nj a#b ''"),
            Some(vec![
                word("a b", true),
                word("c\"d\\x$", true),
                word("ef", true),
                Token::Op('&'),
                Token::Op('&'),
                word("g", false),
                Token::Op('\n'),
                word("ij", false),
                word("a#b", false),
                word("", true),
            ])
        );
        assert_eq!(
            shell_tokens("$x \"$x\""),
            Some(vec![word("$x", false), word("$x", true)])
        );
        // What it cannot read for sure.
        for script in [
            "'a", "\"a", "a\\", "`x`", "$(x)", "${x}", "\"$(x)\"", "\"${x}\"", "\"`x`\"",
        ] {
            assert_eq!(shell_tokens(script), None, "{script}");
        }
    }
}
