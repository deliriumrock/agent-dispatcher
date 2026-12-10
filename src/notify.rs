//! Notifications: a custom command, the desktop and Telegram.
//!
//! Each notification goes out in a separate process that the hook does not wait for: the
//! agent must not stand still while the network answers.

use std::io::Write;
use std::process::{Command, Stdio};
use std::thread;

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

/// Sends the notification to all the recipients that are set up.
pub fn send(note: &Note, settings: &Settings) {
    if note.text.is_empty() {
        return;
    }
    if let Some(command) = settings.get("DISP_NOTIFY_CMD") {
        spawn(Command::new(command).arg(&note.text).arg(&note.title), None);
    }
    if settings.get("DISP_DESKTOP") != Some("0") {
        desktop(&note.text, &note.title);
    }
    // Only the status line goes to Telegram. The token is passed through stdin,
    // so that it does not show in the list of processes.
    if let (Some(token), Some(chat)) = (settings.get("DISP_TG_TOKEN"), settings.get("DISP_TG_CHAT"))
        && which("curl").is_some()
    {
        let config = format!("url = \"https://api.telegram.org/bot{token}/sendMessage\"\n");
        spawn(
            Command::new("curl")
                .args(["-sS", "--max-time", "8", "-o", "/dev/null", "-K", "-"])
                .arg("--data-urlencode")
                .arg(format!("chat_id={chat}"))
                .arg("--data-urlencode")
                .arg(format!("text={}", note.text)),
            Some(config.as_bytes()),
        );
    }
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
    if which(DESKTOP_TOOL).is_none() {
        return false;
    }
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
    spawn(command.arg(text).arg(title), None);
    true
}

/// Starts a process and does not wait for it. A failure to start it does not get in the way
/// of handling the event.
///
/// A background thread reaps the process once it has finished. The hook lives for
/// milliseconds, and the system picks up its children, but the panel and the tray icon run
/// for hours: without this, every notification and every pane label would leave them a
/// zombie until they exit.
pub fn spawn(command: &mut Command, stdin: Option<&[u8]>) {
    command.stdout(Stdio::null()).stderr(Stdio::null());
    command.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let Ok(mut child) = command.spawn() else {
        return;
    };
    if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let _ = pipe.write_all(bytes);
    }
    // If the thread cannot be created, the process just stays unreaped, as before.
    let _ = thread::Builder::new()
        .name("disp-reap".to_string())
        .spawn(move || child.wait());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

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
