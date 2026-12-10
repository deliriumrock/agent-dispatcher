//! A look into a container with the command of the engine: `docker exec` or `podman exec`.
//!
//! This shows the containers whose files cannot be read from the host: on macOS they live in
//! the virtual machine of Docker Desktop, and on Linux the agent may have been started in the
//! container by another user. Nothing is installed in the container: a short `sh` script
//! reads the `/proc` of the container and the files of the agents and prints lines that are
//! parsed here. The container needs only `sh` and the usual utilities (`sed`, `grep`, `tail`,
//! `stat`, `find`): busybox has them too.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::{
    Access, Details, Log, Look, Seen, TAIL_BYTES, TURN_EVENTS, claude_details, claude_file,
    claude_log, codex_details, turn_state,
};
use crate::detect::{self, which};
use crate::hook;

/// How long to wait for the engine to answer: the container may have hung or be paused.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The separator of the parts in the answer of the details script (ASCII RS).
const PART: &str = "\n\u{1e}\n";

/// The look script: the agents in the `/proc` of the container and their files. Prints lines
/// of tab-separated fields:
///
/// - `C <start time> <Claude directory> <file sessions/<pid>.json as one line>`;
/// - `R <Codex directory> <rollout> <modification time> <size> <"id":…> <"cwd":…>
///   <"source":…> <last turn event>`, for the rollouts changed since the start of the
///   Codex process. The event is searched for as `"type":"…"`: a mention in the text of a
///   message is written with escaped quotes and does not match the pattern.
const SCAN: &str = r#"
tck=$(getconf CLK_TCK 2>/dev/null) || tck=100
[ -n "$tck" ] || tck=100
bt=$(sed -n 's/^btime //p' /proc/stat)
for d in /proc/[0-9]*; do
  c=$(cat "$d/comm" 2>/dev/null) || continue
  case $c in claude|codex) ;; *) continue ;; esac
  p=${d#/proc/}
  st=$(sed 's/^.*) //' "$d/stat" 2>/dev/null | cut -d ' ' -f 20)
  [ -n "$st" ] || continue
  env=$(tr '\000' '\n' < "$d/environ" 2>/dev/null)
  home=$(printf '%s\n' "$env" | sed -n 's/^HOME=//p' | head -n 1)
  if [ "$c" = claude ]; then
    cfg=$(printf '%s\n' "$env" | sed -n 's/^CLAUDE_CONFIG_DIR=//p' | head -n 1)
    [ -n "$cfg" ] || cfg=$home/.claude
    f=$cfg/sessions/$p.json
    [ -r "$f" ] || continue
    printf 'C\t%s\t%s\t' "$st" "$cfg"
    tr -d '\n\t' < "$f"
    printf '\n'
  else
    ch=$(printf '%s\n' "$env" | sed -n 's/^CODEX_HOME=//p' | head -n 1)
    [ -n "$ch" ] || ch=$home/.codex
    since=$((bt + st / tck))
    find "$ch/sessions" -name 'rollout-*.jsonl' 2>/dev/null | while IFS= read -r f; do
      m=$(stat -c %Y "$f" 2>/dev/null) || continue
      [ "$m" -ge "$since" ] || continue
      first=$(head -n 1 "$f")
      id=$(printf '%s' "$first" | grep -o '"id":"[^"]*"' | head -n 1)
      cwd=$(printf '%s' "$first" | grep -o '"cwd":"[^"]*"' | head -n 1)
      src=$(printf '%s' "$first" | grep -o '"source":[^,}]*' | head -n 1)
      size=$(stat -c %s "$f" 2>/dev/null)
      last=$(tail -c 2097152 "$f" | grep -oE '"type":"(task_started|task_complete|turn_aborted)"' | tail -n 1)
      printf 'R\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$ch" "$f" "$m" "$size" "$id" "$cwd" "$src" "$last"
    done
  fi
done
"#;

/// The details script: the tail of the log `$1`, the tail of the list of sessions `$2` (if
/// given) and the git root above the directory `$3` with the first line of its `HEAD`; the
/// parts are separated by `PART`.
const DETAILS: &str = r#"
tail -c 2097152 "$1" 2>/dev/null
printf '\n\036\n'
[ -n "$2" ] && tail -c 262144 "$2" 2>/dev/null
printf '\n\036\n'
d=$3
while [ -n "$d" ]; do
  if [ -f "$d/.git/HEAD" ] || [ -f "$d/.git" ]; then
    printf '%s\n' "$d"
    head -n 1 "$d/.git/HEAD" 2>/dev/null
    break
  fi
  [ "$d" = / ] && break
  d=$(dirname "$d")
done
"#;

/// The program of the engine: `docker` or `podman` from `PATH`.
pub(super) fn engine() -> Option<PathBuf> {
    which("docker").or_else(|| which("podman"))
}

/// A look into all running containers. If the engine did not answer, nothing is known about
/// the containers, and no session is closed.
pub(super) fn look(engine: &Path) -> Look {
    let Some(running) = run(engine, &["ps", "-q"]) else {
        return Look::default();
    };
    let mut look = Look {
        everywhere: true,
        ..Look::default()
    };
    for container in running.lines().map(str::trim).filter(|id| !id.is_empty()) {
        let container = container.chars().take(12).collect::<String>();
        match inspect(engine, &container) {
            Some(seen) => {
                look.seen.extend(seen);
                look.inspected.insert(container);
            }
            None => {
                look.blind.insert(container);
            }
        }
    }
    look
}

/// The sessions of agents in the container; `None`: it could not be looked into.
pub(super) fn inspect(engine: &Path, container: &str) -> Option<Vec<Seen>> {
    let output = run(engine, &["exec", "-u", "0", container, "sh", "-c", SCAN])?;
    Some(parse_scan(&output, engine, container))
}

/// Parses the lines of the look script.
fn parse_scan(output: &str, engine: &Path, container: &str) -> Vec<Seen> {
    let seen = |agent, sid, cwd, state, activity, log| Seen {
        agent,
        sid,
        cwd,
        container: container.to_string(),
        state,
        activity,
        access: Access::Exec(engine.to_path_buf()),
        log,
    };
    output
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.as_slice() {
                ["C", start, config, file] => {
                    let (sid, cwd, state) = claude_file(file, start.parse().ok()?)?;
                    let log = claude_log(config, &cwd, &sid);
                    Some(seen("claude", sid, cwd, state, None, log))
                }
                ["R", home, rollout, modified, size, id, cwd, source, last] => {
                    // Service threads (Guardian, subagents) are written with an object as
                    // the source.
                    if !source.starts_with(r#""source":""#) {
                        return None;
                    }
                    let sid = hook::sanitize(quoted(id, "id")?);
                    if sid.is_empty() {
                        return None;
                    }
                    let last = TURN_EVENTS.into_iter().find(|kind| last.contains(kind));
                    let whole = size.parse::<u64>().is_ok_and(|size| size <= TAIL_BYTES);
                    let log = Log::Codex {
                        rollout: (*rollout).to_string(),
                        index: format!("{home}/session_index.jsonl"),
                    };
                    let cwd = quoted(cwd, "cwd").unwrap_or_default().to_string();
                    let state = turn_state(last, whole);
                    Some(seen("codex", sid, cwd, state, modified.parse().ok(), log))
                }
                _ => None,
            }
        })
        .collect()
}

/// The value from `"key":"value"`, as `grep -o` finds it.
fn quoted<'a>(field: &'a str, key: &str) -> Option<&'a str> {
    field
        .strip_prefix(&format!(r#""{key}":""#))?
        .strip_suffix('"')
}

/// The prompt, the answer, the title and the task of a session in the container.
pub(super) fn details(engine: &Path, container: &str, log: &Log, sid: &str, cwd: &str) -> Details {
    let (journal, index) = match log {
        Log::Claude { transcript } => (transcript.as_str(), ""),
        Log::Codex { rollout, index } => (rollout.as_str(), index.as_str()),
    };
    let args = [
        "exec", "-u", "0", container, "sh", "-c", DETAILS, "sh", journal, index, cwd,
    ];
    let output = run(engine, &args).unwrap_or_default();
    parse_details(&output, log, sid, cwd)
}

/// Parses the answer of the details script.
fn parse_details(output: &str, log: &Log, sid: &str, cwd: &str) -> Details {
    let mut parts = output.splitn(3, PART);
    let lines = |part: Option<&str>| -> Vec<String> {
        part.unwrap_or_default().lines().map(str::to_string).collect()
    };
    let journal = lines(parts.next());
    let index = lines(parts.next());
    let git = lines(parts.next());
    let mut details = match log {
        Log::Claude { .. } => claude_details(&journal),
        Log::Codex { .. } => codex_details(&journal, &index, sid),
    };
    details.project = Some(match git.first().filter(|top| !top.is_empty()) {
        Some(top) => {
            let branch = git
                .get(1)
                .and_then(|head| head.trim().strip_prefix("ref: refs/heads/"))
                .unwrap_or_default();
            (detect::base_name(top), branch.to_string())
        }
        None => (detect::base_name(cwd), String::new()),
    });
    details
}

/// Runs the engine with the arguments and returns its output; `None`: an error, a non-zero
/// exit code or no answer within `TIMEOUT`.
fn run(engine: &Path, args: &[&str]) -> Option<String> {
    let mut child = Command::new(engine)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // The output is read in a thread of its own: otherwise a large answer would fill the pipe
    // and the engine would wait.
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::super::State;
    use super::*;

    const ENGINE: &str = "/usr/bin/docker";

    #[test]
    fn scan_lines_become_sessions() {
        let output = concat!(
            "C\t500\t/home/dev/.claude\t",
            r#"{"sessionId":"s1","cwd":"/work/app","status":"busy","procStart":"500"}"#,
            "\n",
            "C\t501\t/home/dev/.claude\t",
            r#"{"sessionId":"old","status":"busy","procStart":"1"}"#,
            "\n",
            "R\t/home/dev/.codex\t/home/dev/.codex/sessions/2026/11/16/rollout-c1.jsonl\t1794830000\t2048\t",
            r#""id":"c1""#,
            "\t",
            r#""cwd":"/work/app""#,
            "\t",
            r#""source":"vscode""#,
            "\t",
            r#""type":"task_complete""#,
            "\n",
            "R\t/home/dev/.codex\t/home/dev/.codex/sessions/2026/11/16/rollout-g1.jsonl\t1794830000\t10\t",
            r#""id":"g1""#,
            "\t",
            r#""cwd":"/work/app""#,
            "\t",
            r#""source":{"subagent":{"other":"guardian""#,
            "\t\n",
            "мусор\n",
        );
        let seen = parse_scan(output, Path::new(ENGINE), "8c0233b8edde");
        let found: Vec<(&str, &str, &str, &State)> = seen
            .iter()
            .map(|one| (one.agent, one.sid.as_str(), one.cwd.as_str(), &one.state))
            .collect();
        assert_eq!(
            found,
            [
                ("claude", "s1", "/work/app", &State::Busy),
                ("codex", "c1", "/work/app", &State::Idle),
            ]
        );
        assert_eq!(seen[0].access, Access::Exec(PathBuf::from(ENGINE)));
        assert_eq!((seen[0].activity, seen[1].activity), (None, Some(1_794_830_000)));
        assert_eq!(
            seen[1].log,
            Log::Codex {
                rollout: "/home/dev/.codex/sessions/2026/11/16/rollout-c1.jsonl".to_string(),
                index: "/home/dev/.codex/session_index.jsonl".to_string(),
            }
        );
    }

    #[test]
    fn long_codex_turns_without_a_visible_start_are_busy() {
        let line = |size: u64| {
            format!(
                "R\t/h\t/h/sessions/r.jsonl\t1794830000\t{size}\t\"id\":\"c1\"\t\"cwd\":\"/w\"\t\"source\":\"cli\"\t\n"
            )
        };
        let state = |size| parse_scan(&line(size), Path::new(ENGINE), "c")[0].state.clone();
        assert_eq!(state(100), State::Idle);
        assert_eq!(state(TAIL_BYTES + 1), State::Busy);
    }

    #[test]
    fn details_come_in_three_parts() {
        let output = [
            concat!(
                "частичная строка\n",
                r#"{"type":"last-prompt","lastPrompt":"Собери билд"}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Готово."}]}}"#,
            ),
            "",
            "/workspaces/nebularix\nref: refs/heads/docs/check\n",
        ]
        .join(PART);
        let log = claude_log("/home/dev/.claude", "/workspaces/nebularix/app", "s1");
        let details = parse_details(&output, &log, "s1", "/workspaces/nebularix/app");
        assert_eq!(details.prompt.as_deref(), Some("Собери билд"));
        assert_eq!(details.reply.as_deref(), Some("Готово."));
        assert_eq!(
            details.project,
            Some(("nebularix".to_string(), "docs/check".to_string()))
        );
        // Without git, the task is the name of the directory of the session.
        let bare = parse_details(&["", "", ""].join(PART), &log, "s1", "/work/app");
        assert_eq!(bare.project, Some(("app".to_string(), String::new())));
    }
}
