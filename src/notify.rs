//! Notifications: a custom command, the desktop and Telegram.
//!
//! Each notification goes out in a separate process that the hook does not wait for: the
//! agent must not stand still while the network answers.

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::Settings;
use crate::detect::which;

/// A notification about an event of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    /// The status line: task, agent, duration, place. No prompt text.
    pub text: String,
    /// The title of the session; it goes to local recipients only.
    pub title: String,
}

/// How long [`deliver`] waits for the programs that bring a notification.
const DELIVERY_WAIT: Duration = Duration::from_secs(10);

/// A program that brings a notification to one recipient.
struct Courier {
    command: Command,
    stdin: Option<Vec<u8>>,
    /// Whether its exit code tells that the notification was not brought. That of a command
    /// the user set up may mean anything.
    code_tells: bool,
}

/// The programs for all the recipients that are set up.
fn couriers(note: &Note, settings: &Settings) -> Vec<Courier> {
    let mut all = Vec::new();
    if note.text.is_empty() {
        return all;
    }
    if let Some(own) = settings.get("DISP_NOTIFY_CMD") {
        let mut command = Command::new(own);
        command.arg(&note.text).arg(&note.title);
        all.push(Courier {
            command,
            stdin: None,
            code_tells: false,
        });
    }
    if settings.get("DISP_DESKTOP") != Some("0")
        && let Some(command) = desktop_command(&note.text, &note.title)
    {
        all.push(Courier {
            command,
            stdin: None,
            code_tells: true,
        });
    }
    // Only the status line goes to Telegram. The token is passed through stdin,
    // so that it does not show in the list of processes.
    if let (Some(token), Some(chat)) = (settings.get("DISP_TG_TOKEN"), settings.get("DISP_TG_CHAT"))
        && which("curl").is_some()
    {
        let config = format!("url = \"https://api.telegram.org/bot{token}/sendMessage\"\n");
        let mut command = Command::new("curl");
        command
            // Without `--fail` an answer that refuses the message ends with code 0.
            .args(["-sS", "--fail", "--max-time", "8"])
            .args(["-o", "/dev/null", "-K", "-"])
            .arg("--data-urlencode")
            .arg(format!("chat_id={chat}"))
            .arg("--data-urlencode")
            .arg(format!("text={}", note.text));
        all.push(Courier {
            command,
            stdin: Some(config.into_bytes()),
            code_tells: true,
        });
    }
    all
}

/// Sends the notification to all the recipients that are set up.
pub fn send(note: &Note, settings: &Settings) {
    for mut courier in couriers(note, settings) {
        spawn(&mut courier.command, courier.stdin.as_deref());
    }
}

/// Sends the notification like [`send`] and waits a few seconds to learn what came of it.
/// Returns whether it went to at least one recipient: `false` when none is set up, when no
/// program could be started, and when those whose exit code tells have failed.
pub fn deliver(note: &Note, settings: &Settings) -> bool {
    let mut sent = false;
    let mut pending = Vec::new();
    for mut courier in couriers(note, settings) {
        if let Some(child) = start(&mut courier.command, courier.stdin.as_deref()) {
            if courier.code_tells {
                pending.push(child);
            } else {
                sent = true;
                reap(child);
            }
        }
    }
    let until = Instant::now() + DELIVERY_WAIT;
    for mut child in pending {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    sent |= status.success();
                    break;
                }
                Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(20)),
                // Still at it, or nobody knows: it has been started.
                _ => {
                    sent = true;
                    reap(child);
                    break;
                }
            }
        }
    }
    sent
}

/// The program that shows notifications on the desktop: `notify-send` on Linux,
/// `osascript` on macOS.
pub const DESKTOP_TOOL: &str = if cfg!(target_os = "macos") {
    "osascript"
} else {
    "notify-send"
};

/// Shows a notification on the desktop: `text` is the heading, `title` the text under it.
/// Returns whether a program to show it was found.
pub fn desktop(text: &str, title: &str) -> bool {
    let Some(mut command) = desktop_command(text, title) else {
        return false;
    };
    spawn(&mut command, None);
    true
}

/// The command that shows a notification on the desktop, if its program is there.
fn desktop_command(text: &str, title: &str) -> Option<Command> {
    which(DESKTOP_TOOL)?;
    let mut command = Command::new(DESKTOP_TOOL);
    if cfg!(target_os = "macos") {
        // The strings go to the script as arguments, not into its source: quotes
        // in the title of the session do not break the script.
        command
            .args(["-e", "on run argv"])
            .args([
                "-e",
                "display notification (item 2 of argv) with title \"disp\" \
                 subtitle (item 1 of argv)",
            ])
            .args(["-e", "end run"]);
    } else {
        command.args(["-a", "disp", "--"]);
    }
    command.arg(text).arg(title);
    Some(command)
}

/// Starts a process and does not wait for it. A failure to start it does not get in the way
/// of handling the event.
///
/// A background thread reaps the process once it has finished. The hook lives for
/// milliseconds, and the system picks up its children, but the panel and the tray icon run
/// for hours: without this, every notification and every pane label would leave them a
/// zombie until they exit.
pub fn spawn(command: &mut Command, stdin: Option<&[u8]>) {
    if let Some(child) = start(command, stdin) {
        reap(child);
    }
}

/// Starts a process with `stdin` as its input. `None` when it cannot be started.
fn start(command: &mut Command, stdin: Option<&[u8]>) -> Option<Child> {
    command.stdout(Stdio::null()).stderr(Stdio::null());
    command.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command.spawn().ok()?;
    if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let _ = pipe.write_all(bytes);
    }
    Some(child)
}

/// Waits for the end of the process in the background.
fn reap(mut child: Child) {
    // If the thread cannot be created, the process just stays unreaped, as before.
    let _ = thread::Builder::new()
        .name("disp-reap".to_string())
        .spawn(move || child.wait());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// The children of this process named `name`: the pid and the state from `/proc/<pid>/stat`.
    fn children_named(name: &str) -> Vec<(u32, char)> {
        let Ok(tasks) = fs::read_dir("/proc/self/task") else {
            return Vec::new();
        };
        tasks
            .flatten()
            .filter_map(|task| fs::read_to_string(task.path().join("children")).ok())
            .flat_map(|list| {
                list.split_whitespace()
                    .filter_map(|pid| pid.parse::<u32>().ok())
                    .collect::<Vec<_>>()
            })
            .filter_map(|pid| {
                let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                let (head, tail) = stat.split_once(") ")?;
                let comm = head.split_once(" (")?.1;
                (comm == name).then(|| (pid, tail.chars().next().unwrap_or('?')))
            })
            .collect()
    }

    #[test]
    fn a_notification_is_sent_when_a_recipient_took_it() {
        let dir = std::env::temp_dir().join(format!("disp-deliver-{}", std::process::id()));
        assert!(fs::create_dir_all(&dir).is_ok());
        let deliver_with = |lines: &str| {
            let conf = dir.join("env");
            assert!(fs::write(&conf, lines).is_ok());
            let note = Note {
                text: "text".to_string(),
                title: String::new(),
            };
            deliver(&note, &Settings::load(&conf))
        };
        let missing = dir.join("missing");
        let off = "DISP_DESKTOP=0\n";
        assert!(!deliver_with(off), "there is no recipient");
        assert!(!deliver_with(&format!(
            "{off}DISP_NOTIFY_CMD={}\n",
            missing.display()
        )));
        assert!(deliver_with(&format!("{off}DISP_NOTIFY_CMD=/bin/true\n")));
        // The command may end with any code once it has brought the notification.
        assert!(deliver_with(&format!("{off}DISP_NOTIFY_CMD=/bin/false\n")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn finished_processes_are_reaped() {
        // A copy of `true` under a name of its own: its children cannot be mistaken for
        // those of other tests.
        let dir = std::env::temp_dir().join(format!("disp-reap-{}", std::process::id()));
        assert!(fs::create_dir_all(&dir).is_ok());
        let program = dir.join("disp-reap-probe");
        assert!(fs::copy("/bin/true", &program).is_ok());
        for _ in 0..3 {
            spawn(&mut Command::new(&program), None);
        }
        spawn(Command::new("cat").arg("-"), Some(b"stdin"));
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut left = children_named("disp-reap-probe");
        while !left.is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
            left = children_named("disp-reap-probe");
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(left.is_empty(), "не забраны: {left:?}");
    }
}
