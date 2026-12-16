//! The programs the postman runs: `gh` to look at a pull request and to comment on it, and
//! `disp say` to type into the pane of an agent. These are all of them, with these
//! arguments: it never merges, pushes or answers a permission request.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use disp::config::Settings;
use disp::detect::{run_until, which};
use disp::notify::{self, Note};
use disp::text::{emit, local_time, oneline};
use serde::Deserialize;

/// How long `gh` may take.
const GITHUB_WAIT: Duration = Duration::from_secs(30);

/// How long `disp say` may take. It gives up by itself after a few seconds.
const SAY_WAIT: Duration = Duration::from_secs(60);

/// Variables that would send `gh` to another repository than that of the project.
const ASTRAY: [&str; 4] = ["GH_REPO", "GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"];

/// A pull request as GitHub has it.
#[derive(Clone, Debug, Deserialize)]
pub struct Pull {
    /// What GitHub knows it by. No other pull request has it, and it stays the same when the
    /// repository gets another name or owner.
    pub id: String,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub state: String,
    /// The branch it comes from.
    #[serde(rename = "headRefName")]
    pub branch: String,
    /// Its address.
    pub url: String,
    /// The comments on it.
    comments: Vec<Comment>,
}

#[derive(Clone, Debug, Deserialize)]
struct Comment {
    body: String,
    /// Whether the owner's account wrote it: all agents post from there.
    #[serde(rename = "viewerDidAuthor")]
    own: bool,
}

impl Pull {
    /// The texts of the comments from the owner's account. A stranger cannot make a letter
    /// look posted.
    pub fn comments(&self) -> impl Iterator<Item = &str> {
        self.comments
            .iter()
            .filter(|comment| comment.own)
            .map(|comment| comment.body.as_str())
    }

    /// Whether it is open still.
    pub fn is_open(&self) -> bool {
        self.state == "OPEN"
    }
}

/// What came of typing into a pane, by the exit code of `disp say`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Said {
    /// The text was sent.
    Sent,
    /// Nothing was typed, and nothing will be: what `disp say` told.
    Impossible(String),
    /// Nothing was typed now: the pane is in focus.
    Focused,
    /// Nothing was typed now: the agent is busy, or the list of disp is.
    Busy(String),
    /// The text was or may have been typed, and nobody knows that it was sent.
    Unsent(String),
}

/// The way to the other programs. In a dry run it only tells what it would do.
#[derive(Debug)]
pub struct Outside {
    /// Whether nothing is to be done but to tell what would be.
    pub dry: bool,
    /// The settings of disp: how to notify the owner.
    pub settings: Settings,
}

impl Outside {
    /// Tells on the terminal, or in the log of whoever started the postman, what happens.
    pub fn tell(&self, text: &str) {
        let time = local_time(disp::config::now(), "%Y-%m-%d %H:%M:%S");
        let would = if self.dry { "[dry run] " } else { "" };
        emit(&format!("{time}  {would}{}\n", oneline(text)));
    }

    /// Notifies the owner the way disp does. `title` stays on this machine. Returns whether
    /// the notification went out.
    pub fn notify(&self, text: &str, title: &str) -> bool {
        let note = Note {
            text: format!("postman: {text}"),
            title: title.to_string(),
        };
        let sent = self.dry || notify::deliver(&note, &self.settings);
        let what = if sent { "notify" } else { "could not notify" };
        self.tell(&format!("{what}: {text} — {title}"));
        sent
    }

    /// The pull request `number` of the repository in `top`. `None` when GitHub, or `gh`,
    /// did not answer. This only reads, so a dry run does it as well.
    pub fn pull(&self, top: &Path, number: u64) -> Option<Pull> {
        let number = number.to_string();
        let mut command = github(top);
        command.args([
            "pr",
            "view",
            &number,
            "--json",
            "id,state,headRefName,url,comments",
        ]);
        let answer = run_until(&mut command, Instant::now() + GITHUB_WAIT).ok()?;
        serde_json::from_str(&answer).ok()
    }

    /// Puts the comment in the file `text` on the very pull request GitHub told of, whatever the
    /// settings in `top` lead to now. Returns whether GitHub confirmed it: when it did not, the
    /// comment may be there all the same.
    pub fn comment(&self, top: &Path, pull: &Pull, text: &Path) -> bool {
        let mut command = github(top);
        command
            .args(["pr", "comment", &pull.url, "--body-file"])
            .arg(text);
        self.dry || run_until(&mut command, Instant::now() + GITHUB_WAIT).is_ok()
    }

    /// Types `text` to the session `session` with `disp say`. What it answers goes to the
    /// file `answer`.
    pub fn say(&self, session: &str, text: &str, answer: &Path) -> Said {
        if self.dry {
            return Said::Sent;
        }
        let Ok(out) = File::create(answer) else {
            return Said::Impossible(format!("{} cannot be written", answer.display()));
        };
        let started = Command::new(disp_program())
            .args(["say", session, text])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(out)
            .spawn();
        let mut child = match started {
            Ok(child) => child,
            Err(err) => return Said::Impossible(format!("disp: {err}")),
        };
        let until = Instant::now() + SAY_WAIT;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let told = oneline(&fs::read_to_string(answer).unwrap_or_default());
        match code {
            Some(0) => Said::Sent,
            Some(1 | 2) => Said::Impossible(told),
            Some(3) => Said::Focused,
            Some(4) => Said::Busy(told),
            // 5, a code nobody knows, a signal or no end: it may have been typed.
            _ => Said::Unsent(told),
        }
    }
}

/// `gh` for the repository in `top`, never asking anything.
fn github(top: &Path) -> Command {
    let mut command = Command::new("gh");
    command
        .current_dir(top)
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1");
    for variable in ASTRAY {
        command.env_remove(variable);
    }
    command
}

/// `disp` from `PATH`, or the one next to the postman: a service may have a short `PATH`.
fn disp_program() -> PathBuf {
    which("disp")
        .or_else(|| {
            let beside = std::env::current_exe().ok()?.with_file_name("disp");
            beside.is_file().then_some(beside)
        })
        .unwrap_or_else(|| PathBuf::from("disp"))
}
