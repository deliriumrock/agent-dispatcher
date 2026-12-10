//! How `disp-tray --detach` learns whether the icon is shown.
//!
//! `--detach` starts the icon as a separate process with the `CHILD` flag and a pipe in
//! place of stdout. The icon writes one line to the pipe (`READY`, `RUNNING` or an error
//! text) and lets go of it: `/dev/null` is left in place of stdout. `--detach` reads the
//! pipe to its end, but no longer than `TIMEOUT`, and only then answers `disp`.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::Child;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use disp::tr;

/// The flag with which `--detach` starts the icon itself. The help does not list it: a
/// human does not need it.
pub const CHILD: &str = "--detached-child";

/// How long `--detach` waits for the icon to answer. Connecting to D-Bus or to the menu
/// bar takes a fraction of a second; an icon that stays silent longer counts as failed.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// The line in the pipe: the icon is shown.
const READY: &str = "ready";
/// The line in the pipe: the icon was already in the tray.
const RUNNING: &str = "running";

/// The result of starting the icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The icon is shown.
    Shown,
    /// The icon was already in the tray.
    Running,
    /// The icon is not shown; a text for a human.
    Failed(String),
}

/// Tells the start result through the `--detach` pipe and lets go of the pipe.
///
/// Write errors do not matter: a closed pipe means that `--detach` no longer waits. The
/// pipe is let go so that `--detach` sees its end and exits while the icon keeps running,
/// and so that a late write to stdout does not fail on a closed pipe.
pub fn report(outcome: &Outcome) {
    let line = match outcome {
        Outcome::Shown => READY,
        Outcome::Running => RUNNING,
        Outcome::Failed(text) => text,
    };
    {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
    if let Ok(null) = File::options().write(true).open("/dev/null") {
        let _ = rustix::stdio::dup2_stdout(&null);
    }
}

/// Waits for the result from the icon `child`, started with a pipe in place of stdout:
/// reads the pipe to its end, but no longer than `timeout`. `log` is where the icon writes
/// its errors; the answer points to it if the icon exited silently.
///
/// An icon that did not answer in time is stopped: otherwise it could appear later, when
/// `disp` has already reported a failure.
pub fn wait(child: &mut Child, timeout: Duration, log: &Path) -> Outcome {
    let Some(mut pipe) = child.stdout.take() else {
        return Outcome::Failed(tr!(
            "the icon was started without a channel for its answer",
            "значок запущен без канала для ответа",
            "значок запущено без каналу для відповіді"
        ));
    };
    let (sender, answer) = mpsc::channel();
    // The thread does not hold up the exit: if there is no answer, `--detach` exits without it.
    thread::spawn(move || {
        let mut text = String::new();
        let _ = sender.send(pipe.read_to_string(&mut text).map(|_| text));
    });
    match answer.recv_timeout(timeout) {
        Ok(Ok(text)) => match text.trim() {
            READY => Outcome::Shown,
            RUNNING => Outcome::Running,
            said => {
                // The icon did not show up and is exiting; reaping it tells what it exited with.
                let status = child
                    .wait()
                    .map_or_else(|err| err.to_string(), |status| status.to_string());
                Outcome::Failed(if said.is_empty() {
                    let log = log.display();
                    tr!(
                        "the icon exited ({status}); details are in {log}",
                        "значок вышел ({status}); подробности — в {log}",
                        "значок завершився ({status}); подробиці — у {log}"
                    )
                } else {
                    said.to_string()
                })
            }
        },
        Ok(Err(err)) => Outcome::Failed(tr!(
            "the icon answer was not read: {err}",
            "не прочитан ответ значка: {err}",
            "відповідь значка не прочитано: {err}"
        )),
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            let (seconds, log) = (timeout.as_secs(), log.display());
            Outcome::Failed(tr!(
                "the icon did not answer in {seconds} s and was stopped; details are in {log}",
                "значок не ответил за {seconds} с и остановлен; подробности — в {log}",
                "значок не відповів за {seconds} с і його зупинено; подробиці — у {log}"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    /// Runs `sh -c script` with a pipe in place of stdout, as `--detach` starts the icon.
    fn child(script: &str) -> Child {
        // The test expectations are written in Russian.
        disp::i18n::set(disp::i18n::Lang::Ru);
        Command::new("sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("sh")
    }

    fn log() -> &'static Path {
        Path::new("/state/tray.log")
    }

    #[test]
    fn shown_icon_answers_while_it_keeps_running() {
        // It answered, let go of the pipe and keeps running: the answer comes at once,
        // without the timeout.
        let mut icon = child("echo ready; exec >/dev/null; exec sleep 30");
        let begun = Instant::now();
        assert_eq!(wait(&mut icon, TIMEOUT, log()), Outcome::Shown);
        assert!(begun.elapsed() < Duration::from_secs(5));
        assert!(matches!(icon.try_wait(), Ok(None)), "значок должен работать дальше");
        let _ = icon.kill();
        let _ = icon.wait();
    }

    #[test]
    fn running_and_failure_answers_are_told_apart() {
        assert_eq!(wait(&mut child("echo running"), TIMEOUT, log()), Outcome::Running);
        assert_eq!(
            wait(&mut child("echo 'значок не создан: нет D-Bus'; exit 1"), TIMEOUT, log()),
            Outcome::Failed("значок не создан: нет D-Bus".to_string())
        );
    }

    #[test]
    fn silent_exit_points_to_the_log() {
        let Outcome::Failed(text) = wait(&mut child("exit 7"), TIMEOUT, log()) else {
            panic!("молчаливый выход — это неудача");
        };
        assert!(text.contains('7') && text.contains("/state/tray.log"), "{text}");
    }

    #[test]
    fn silent_icon_is_stopped_after_the_timeout() {
        let mut icon = child("exec sleep 30");
        let outcome = wait(&mut icon, Duration::from_millis(200), log());
        assert!(matches!(&outcome, Outcome::Failed(text) if text.contains("не ответил")));
        assert!(matches!(icon.try_wait(), Ok(Some(_))), "значок должен быть остановлен");
    }
}
