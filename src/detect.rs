//! What the dispatcher learns about the environment of a session by itself: where it runs,
//! what task it is on and what the agent called it.

use std::env;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde_json::{Map, Value};

use crate::config::{Settings, env_nonempty};
use crate::panes;

/// How many bytes from the end of the transcript to look through first and, if the title is
/// not there, afterwards.
const TRANSCRIPT_WINDOWS: [u64; 2] = [256 * 1024, 4 * 1024 * 1024];
/// Title records are short; long lines of the transcript are not parsed.
const TITLE_LINE_MAX: usize = 8192;
/// How long to wait for zellij to answer.
const ZELLIJ_TIMEOUT: Duration = Duration::from_secs(2);
/// How many bytes from the end of the list of Codex sessions to look through in search of
/// the title.
const CODEX_INDEX_WINDOW: u64 = 1024 * 1024;
/// How many bytes from the start of the transcript to look through in search of the launch
/// directory.
const TRANSCRIPT_HEAD: u64 = 256 * 1024;
/// How many bytes from the end of the transcript to look through in search of the record that
/// the conversation was continued: it is the last one, nothing is written after it.
const TRANSCRIPT_TAIL: u64 = 16 * 1024;
/// Service directories inside a project: they do not count as a project themselves.
const SERVICE_DIRS: [&str; 18] = [
    "src",
    "lib",
    "test",
    "tests",
    "docs",
    "doc",
    "bin",
    "scripts",
    "assets",
    "include",
    "examples",
    "dist",
    "build",
    "target",
    "out",
    "tmp",
    "node_modules",
    "vendor",
];
/// The manifests by which a directory is taken as the root of a project when it is not a
/// repository.
const PROJECT_MARKERS: [&str; 11] = [
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "CMakeLists.txt",
    "Makefile",
    "setup.py",
    "composer.json",
    "Gemfile",
];

/// Where the session runs: `zellij:session#pane`, `tmux:pane`, `vscode`, the terminal name.
pub fn place() -> String {
    place_from(&|key: &str| env_nonempty(key))
}

/// The place by the environment variables that `var` returns.
pub(crate) fn place_from(var: &dyn Fn(&str) -> Option<String>) -> String {
    if var("ZELLIJ").is_some() || var("ZELLIJ_SESSION_NAME").is_some() {
        let session = var("ZELLIJ_SESSION_NAME").unwrap_or_else(|| "?".to_string());
        let pane = var("ZELLIJ_PANE_ID").unwrap_or_else(|| "?".to_string());
        return format!("zellij:{session}#{pane}");
    }
    if var("TMUX").is_some() {
        return format!(
            "tmux:{}",
            var("TMUX_PANE").unwrap_or_else(|| "?".to_string())
        );
    }
    let term_program = var("TERM_PROGRAM");
    let in_vscode = [
        "VSCODE_PID",
        "VSCODE_IPC_HOOK",
        "VSCODE_IPC_HOOK_CLI",
        "VSCODE_CWD",
    ]
    .iter()
    .any(|key| var(key).is_some());
    if term_program.as_deref() == Some("vscode") || in_vscode {
        return "vscode".to_string();
    }
    if let Some(program) = term_program {
        return program;
    }
    if var("GHOSTTY_RESOURCES_DIR").is_some() {
        return "ghostty".to_string();
    }
    "tty".to_string()
}

/// The app whose window runs the session, when the agent works inside one rather than in
/// a terminal: `claude-desktop` for Claude Code in Claude Desktop, `chatgpt` for Codex in
/// the ChatGPT desktop app, `vscode` for either agent in the editor extension.
///
/// Such a session has no terminal pane. When the app itself was started from a zellij
/// pane, the hook still inherits that pane's variables, and a place taken from them
/// would send the Enter of `disp yes` into a pane that runs something else. The app is
/// therefore checked before any terminal variable.
pub fn app_place(agent: &str) -> Option<&'static str> {
    app_place_from(agent, &|key: &str| env_nonempty(key))
}

/// The app of [`app_place`] by the variables that `var` returns.
fn app_place_from(agent: &str, var: &dyn Fn(&str) -> Option<String>) -> Option<&'static str> {
    match agent {
        // Claude Code names what started it in `CLAUDE_CODE_ENTRYPOINT`: `cli` in a
        // terminal, `claude-vscode` in the editor extension, `claude-desktop` in the Code
        // tab of Claude Desktop (`claude-desktop-3p` with a third-party model provider)
        // and `local-agent` in its Cowork mode.
        "claude" => match var("CLAUDE_CODE_ENTRYPOINT")?.as_str() {
            "claude-vscode" => Some("vscode"),
            "claude-desktop" | "claude-desktop-3p" | "local-agent" => Some("claude-desktop"),
            _ => None,
        },
        // An app that embeds Codex starts its own `codex app-server` and tells it the
        // client name to report: `codex_vscode` in the editor extension, `Codex Desktop`
        // in the ChatGPT app. Codex runs hooks with the server's whole environment.
        "codex" => {
            let client = var("CODEX_INTERNAL_ORIGINATOR_OVERRIDE")?.to_ascii_lowercase();
            if client.contains("vscode") {
                Some("vscode")
            } else if client.contains("desktop") {
                Some("chatgpt")
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The directory the agent was started in. `cwd` is the current directory from the event:
/// the agent leaves the launch directory for subdirectories and temporary directories, so the
/// task is not taken from it.
///
/// Claude Code passes the project directory to the hook in `CLAUDE_PROJECT_DIR`; without the
/// variable, it is taken from the first record of the transcript. For the other agents, it
/// is the directory of the first event of the session.
pub fn launch_dir(agent: &str, transcript: &str, cwd: &str) -> String {
    if agent == "claude" {
        if let Some(dir) = env_nonempty("CLAUDE_PROJECT_DIR") {
            return dir;
        }
        if !transcript.is_empty()
            && let Some(dir) = transcript_first_cwd(Path::new(transcript))
        {
            return dir;
        }
    }
    cwd.to_string()
}

/// The launch directory of a Claude Code session by its id: from the transcript, which
/// Claude Code keeps as `projects/<project>/<id>.jsonl` in its directory
/// (`$CLAUDE_CONFIG_DIR` or `~/.claude`). Needed for records made before the session began
/// to remember its launch directory.
pub fn claude_launch_dir(sid: &str) -> Option<String> {
    if sid.is_empty() {
        return None;
    }
    let home = env_nonempty("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| env_nonempty("HOME").map(|home| PathBuf::from(home).join(".claude")))?;
    let name = format!("{sid}.jsonl");
    fs::read_dir(home.join("projects"))
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path().join(&name)))
        .find(|transcript| transcript.is_file())
        .and_then(|transcript| transcript_first_cwd(&transcript))
}

/// The directory from the first record of a Claude Code transcript that names one.
fn transcript_first_cwd(path: &Path) -> Option<String> {
    let mut head = Vec::new();
    File::open(path)
        .ok()?
        .take(TRANSCRIPT_HEAD)
        .read_to_end(&mut head)
        .ok()?;
    head.split(|byte| *byte == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok())
        .filter(|line| line.contains("\"cwd\":"))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|record| {
            record
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|dir| !dir.is_empty())
                .map(str::to_string)
        })
}

/// Which Codex process runs the hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodexHost {
    /// The agent itself, or it is not known which: the place comes from the environment of
    /// the hook.
    Agent,
    /// The shared background process `codex app-server`. Codex 0.169 runs hooks in it, and
    /// there is one for all sessions, started once from some single pane. The environment
    /// variables of the hook are its own, and they cannot tell where the session runs: all
    /// Codex sessions would end up in that first pane. The place is looked up by the
    /// interface process (`codex_place`).
    Daemon,
    /// The server of the Codex extension in VS Code (and in its forks): such a session has no
    /// terminal window, it runs in the editor.
    Editor,
}

/// Which Codex process runs this hook: looks at the ancestors in `/proc`.
pub fn codex_host() -> CodexHost {
    codex_host_in(Path::new("/proc"), std::process::id())
}

fn codex_host_in(proc: &Path, pid: u32) -> CodexHost {
    let server = ancestor_in(proc, pid, |args| {
        is_codex(args) && args.iter().any(|arg| arg == "app-server")
    });
    let Some(args) = server else {
        return CodexHost::Agent;
    };
    // The program is the one of the first two arguments that is `codex` (see `is_codex`).
    let program = args.iter().take(2).find(|arg| base_name(arg) == "codex");
    if program.is_some_and(|program| in_editor_extension(program)) {
        CodexHost::Editor
    } else {
        CodexHost::Daemon
    }
}

/// Whether the hook was started by a spare process of Claude Code
/// (`claude bg-spare --bg-spare <socket>`).
///
/// Claude Code keeps such processes ready for background sessions. A spare process reports
/// the start of its session right at launch, and it may never get any work: then it exits
/// silently, and an empty session would be left in the list.
pub fn under_claude_spare() -> bool {
    ancestor_in(Path::new("/proc"), std::process::id(), is_claude_spare).is_some()
}

/// A spare process of Claude Code: its command line has `--bg-spare`.
fn is_claude_spare(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--bg-spare")
}

/// The arguments of the nearest ancestor of the process `pid` for which `wanted` is true. The
/// hook is started through a shell, so several ancestors are looked at.
fn ancestor_in(proc: &Path, pid: u32, wanted: impl Fn(&[String]) -> bool) -> Option<Vec<String>> {
    let mut pid = pid;
    for _ in 0..6 {
        let parent = parent_pid(proc, pid).filter(|parent| *parent > 1)?;
        let args = cmdline(proc, parent);
        if wanted(&args) {
            return Some(args);
        }
        pid = parent;
    }
    None
}

/// The session in which the conversation from the Claude Code transcript `transcript` was
/// continued.
///
/// When a session is sent to the background, Claude Code continues the conversation in a new
/// session, and appends to the transcript of the old one, as its last record,
/// `{"type":"continued-in","continuedInSessionId":"<new>"}`. The old session sends neither
/// Stop nor SessionEnd then. If the conversation went on in the old session after this
/// record (there is a `user` or `assistant` record), it continues there.
pub fn claude_continued_in(transcript: &Path) -> Option<String> {
    let (lines, _) = crate::observe::tail_lines(transcript, TRANSCRIPT_TAIL);
    for line in lines.iter().rev() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match record.get("type").and_then(Value::as_str) {
            Some("continued-in") => {
                return record
                    .get("continuedInSessionId")
                    .and_then(Value::as_str)
                    .filter(|sid| !sid.is_empty())
                    .map(str::to_string);
            }
            Some("user" | "assistant") => return None,
            _ => {}
        }
    }
    None
}

/// A program from the Codex extension for the editor: `~/.vscode/extensions/openai.chatgpt-…`.
/// It lies the same way under `~/.vscode-server` and in the forks of VS Code
/// (`~/.cursor/extensions/…`).
fn in_editor_extension(program: &str) -> bool {
    let parts: Vec<&std::ffi::OsStr> = Path::new(program)
        .components()
        .map(|part| part.as_os_str())
        .collect();
    parts.windows(2).any(|pair| {
        pair[0] == "extensions"
            && pair[1]
                .to_str()
                .is_some_and(|name| name.starts_with("openai.chatgpt"))
    })
}

/// Where a Codex session with the working directory `cwd` runs, if the hook was started by
/// its background process: the place is taken from the environment of a Codex interface
/// process with the same current directory. If such processes are in different places,
/// `prefer` is chosen when it is among them, and otherwise the place is unknown: there must
/// be no guessing, as Enter is pressed by the place.
pub fn codex_place(cwd: &str, prefer: Option<&str>) -> Option<String> {
    codex_place_in(Path::new("/proc"), cwd, prefer)
}

fn codex_place_in(proc: &Path, cwd: &str, prefer: Option<&str>) -> Option<String> {
    let mut found: Vec<String> = Vec::new();
    for entry in fs::read_dir(proc).ok()?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let args = cmdline(proc, pid);
        if !is_codex(&args) || args.iter().any(|arg| arg == "app-server") {
            continue;
        }
        let dir = proc.join(pid.to_string());
        if fs::read_link(dir.join("cwd")).ok().as_deref() != Some(Path::new(cwd)) {
            continue;
        }
        let Ok(environ) = fs::read(dir.join("environ")) else {
            continue;
        };
        let vars: Vec<(String, String)> = environ
            .split(|byte| *byte == 0)
            .filter_map(|item| {
                let text = String::from_utf8_lossy(item);
                let (key, value) = text.split_once('=')?;
                Some((key.to_string(), value.to_string()))
            })
            .collect();
        let var = |key: &str| {
            vars.iter()
                .find(|(name, value)| name == key && !value.is_empty())
                .map(|(_, value)| value.clone())
        };
        let place = place_from(&var);
        if !found.contains(&place) {
            found.push(place);
        }
    }
    match found.as_slice() {
        [one] => Some(one.clone()),
        many => prefer
            .filter(|wanted| many.iter().any(|place| place == wanted))
            .map(str::to_string),
    }
}

/// The parent of a process by `/proc/<pid>/stat`.
fn parent_pid(proc: &Path, pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(proc.join(pid.to_string()).join("stat")).ok()?;
    // The name of the process in parentheses may contain spaces: the fields are counted
    // after the last ")".
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// The command line arguments of a process.
pub(crate) fn cmdline(proc: &Path, pid: u32) -> Vec<String> {
    fs::read(proc.join(pid.to_string()).join("cmdline"))
        .map(|bytes| {
            bytes
                .split(|byte| *byte == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// A Codex process: the program itself or its node wrapper (`node …/bin/codex`).
pub(crate) fn is_codex(args: &[String]) -> bool {
    args.iter().take(2).any(|arg| base_name(arg) == "codex")
}

/// The name of the task and the branch for a working directory: the name of the directory of
/// the git repository (or worktree), and outside a repository the name of the directory
/// itself.
pub fn project(cwd: &str) -> (String, String) {
    match git_toplevel(Path::new(cwd)) {
        Some(top) => (base_name(&top.to_string_lossy()), git_branch(&top)),
        None => (base_name(cwd), String::new()),
    }
}

/// The last component of a path, as with the `basename` utility.
pub fn base_name(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() {
            String::new()
        } else {
            "/".to_string()
        };
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
}

/// The nearest directory up the tree that has `.git`. As with git, the search does not go up
/// into the directories of `GIT_CEILING_DIRECTORIES`; the starting directory itself is
/// always checked.
pub fn git_toplevel(cwd: &Path) -> Option<PathBuf> {
    let ceilings: Vec<PathBuf> = env::var_os("GIT_CEILING_DIRECTORIES")
        .map(|list| env::split_paths(&list).collect())
        .unwrap_or_default();
    cwd.ancestors()
        .filter(|dir| !dir.as_os_str().is_empty())
        .take_while(|dir| *dir == cwd || !ceilings.iter().any(|ceiling| ceiling == dir))
        .find(|dir| is_repository(&dir.join(".git")))
        .map(Path::to_path_buf)
}

/// Whether this is a real `.git`: a directory with `HEAD` or a pointer file (worktree,
/// submodule). Git skips an empty `.git` directory left over from something and looks
/// further up, and so does this. One that cannot be looked into is not taken for empty.
fn is_repository(dot_git: &Path) -> bool {
    match fs::metadata(dot_git.join("HEAD")) {
        Ok(head) => head.is_file(),
        Err(err) if err.kind() == ErrorKind::PermissionDenied => dot_git.exists(),
        Err(_) => dot_git.is_file(),
    }
}

/// The file the agent wrote or changed with the tool of the event. `None` if the event is
/// not about writing a file.
///
/// Claude Code and Gemini CLI pass the path in the data of the tool, Codex in the text of the
/// `apply_patch` edit. Shell commands are not parsed: they do not tell whether a file was read
/// or written.
pub fn written_path(payload: &Map<String, Value>, cwd: &str) -> Option<PathBuf> {
    let tool = payload.get("tool_name")?.as_str()?;
    let input = payload.get("tool_input")?;
    let text = |key: &str| input.get(key).and_then(Value::as_str).map(str::to_string);
    let raw = match tool {
        "Write" | "Edit" | "MultiEdit" | "write_file" | "replace" => text("file_path")?,
        "NotebookEdit" => text("notebook_path")?,
        "apply_patch" => patched_file(input.get("command")?)?,
        _ => return None,
    };
    let path = PathBuf::from(raw);
    Some(if path.is_absolute() {
        path
    } else {
        Path::new(cwd).join(path)
    })
}

/// The first file that an edit in the `apply_patch` format adds or changes.
fn patched_file(command: &Value) -> Option<String> {
    let patch = match command {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    patch.lines().find_map(|line| {
        line.strip_prefix("*** Add File: ")
            .or_else(|| line.strip_prefix("*** Update File: "))
            .map(|path| path.trim().to_string())
    })
}

/// The project directory that `path` belongs to, for an agent started in `root`. `is_dir`:
/// `path` itself is a directory (the current directory of the agent, for example); `known`:
/// the project already found for this session. `None`: there is nothing to change.
///
/// If the agent was started inside a git repository, the project is that repository, and
/// its subdirectories do not count as separate projects. Otherwise a directory with a mark
/// of a project is looked for on the way from `root` to `path`: first a repository (`.git`),
/// then a manifest (`Cargo.toml`, `package.json` and so on); of several, the one nearest to
/// `root` is taken. If there are no marks, the project is the directory nearest to `path`,
/// not counting service ones such as `src` and `tests`. Paths outside `root` (temporary
/// directories, settings in the home directory) and files right in `root` give no project.
pub fn project_dir(root: &str, path: &Path, is_dir: bool, known: Option<&str>) -> Option<String> {
    if git_toplevel(Path::new(root)).is_some() {
        return None;
    }
    subproject(Path::new(root), path, is_dir, known.map(Path::new))
}

/// The subdirectory of `root` that looks like a project, on the way to `path`; see
/// [`project_dir`].
fn subproject(root: &Path, path: &Path, is_dir: bool, known: Option<&Path>) -> Option<String> {
    let inside = path.strip_prefix(root).ok()?;
    if inside
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    // The directories from the first subdirectory of `root` to the directory where `path` is.
    let depth = inside.components().count() - usize::from(!is_dir);
    let mut dirs = Vec::with_capacity(depth);
    let mut dir = root.to_path_buf();
    for part in inside.components().take(depth) {
        dir.push(part);
        dirs.push(dir.clone());
    }
    let has = |dir: &PathBuf, marker: &str| dir.join(marker).symlink_metadata().is_ok();
    let marked = dirs.iter().find(|dir| has(dir, ".git")).or_else(|| {
        dirs.iter()
            .find(|dir| PROJECT_MARKERS.iter().any(|marker| has(dir, marker)))
    });
    if let Some(project) = marked {
        return Some(project.to_string_lossy().into_owned());
    }
    // There are no marks of a project: this is a guess, and it does not override a project
    // already known while the agent writes inside it or into a directory above it.
    if known.is_some_and(|known| path.starts_with(known)) {
        return None;
    }
    let guess = dirs.iter().rev().find(|dir| {
        dir.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| !name.starts_with('.') && !SERVICE_DIRS.contains(&name))
    })?;
    if known.is_some_and(|known| known.starts_with(guess)) {
        return None;
    }
    Some(guess.to_string_lossy().into_owned())
}

/// The current branch of the repository; empty if HEAD is not on a branch.
fn git_branch(top: &Path) -> String {
    let dot_git = top.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        // A worktree and a submodule: `.git` is a file with the line `gitdir: <path>`.
        let Ok(pointer) = fs::read_to_string(&dot_git) else {
            return String::new();
        };
        let Some(target) = pointer.trim().strip_prefix("gitdir:") else {
            return String::new();
        };
        let target = Path::new(target.trim());
        if target.is_absolute() {
            target.to_path_buf()
        } else {
            top.join(target)
        }
    };
    let Ok(head) = fs::read_to_string(git_dir.join("HEAD")) else {
        return String::new();
    };
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .unwrap_or("")
        .to_string()
}

/// The short title of the session `sid` that the agent made up itself.
///
/// Claude Code writes it to the transcript (`ai-title` records, `custom-title` after
/// `/rename`). Codex keeps a list of its sessions with titles. If there is no title there, as
/// for the other agents, the title of the zellij pane is taken: Codex puts "topic | project"
/// there. Asking zellij costs tens of milliseconds, so it is done only with `full`.
pub fn agent_title(
    agent: &str,
    sid: &str,
    transcript: &str,
    full: bool,
    dir: &str,
    place: &str,
    settings: &Settings,
) -> Option<String> {
    if agent == "claude" {
        if transcript.is_empty() {
            return None;
        }
        return transcript_title(Path::new(transcript));
    }
    if agent == "codex"
        && let Some(title) = codex_index().and_then(|index| codex_title(&index, sid))
    {
        return Some(title);
    }
    if !full || settings.get("DISP_PANE_TITLE") == Some("0") {
        return None;
    }
    let (zellij, pane) = crate::panes::target(place)?;
    let raw = pane_title(zellij, pane)?;
    clean_pane_title(&raw, agent, dir)
}

/// The list of Codex sessions: `$DISP_CODEX_INDEX`, otherwise `session_index.jsonl` in the
/// Codex directory (`$CODEX_HOME` or `~/.codex`).
fn codex_index() -> Option<PathBuf> {
    if let Some(path) = env_nonempty("DISP_CODEX_INDEX") {
        return Some(PathBuf::from(path));
    }
    let home = env_nonempty("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| env_nonempty("HOME").map(|home| PathBuf::from(home).join(".codex")))?;
    Some(home.join("session_index.jsonl"))
}

/// The title of the session `sid` from the list of Codex sessions: the `thread_name` field
/// of the last record with this `id`.
fn codex_title(index: &Path, sid: &str) -> Option<String> {
    if sid.is_empty() {
        return None;
    }
    let tail = read_tail(index, CODEX_INDEX_WINDOW)?;
    let text = String::from_utf8_lossy(&tail);
    text.lines()
        .rev()
        .filter(|line| line.contains(sid))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|record| record.get("id").and_then(Value::as_str) == Some(sid))
        .and_then(|record| {
            record
                .get("thread_name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|title| !title.is_empty())
}

/// The title from a Claude Code transcript: the last one set with `/rename`,
/// or, if there is none, the last one the agent itself made up.
fn transcript_title(path: &Path) -> Option<String> {
    for window in TRANSCRIPT_WINDOWS {
        let tail = read_tail(path, window)?;
        if let Some(title) = scan_titles(&tail) {
            return Some(title);
        }
        if (tail.len() as u64) < window {
            break;
        }
    }
    None
}

/// The last `window` bytes of the file.
fn read_tail(path: &Path, window: u64) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(window)))
        .ok()?;
    let mut tail = Vec::new();
    file.take(window).read_to_end(&mut tail).ok()?;
    Some(tail)
}

/// Looks for title records among the lines of the transcript.
fn scan_titles(data: &[u8]) -> Option<String> {
    let (mut custom, mut ai) = (None, None);
    for line in data.split(|byte| *byte == b'\n') {
        if line.len() > TITLE_LINE_MAX {
            continue;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        if !text.contains("\"type\":\"ai-title\"") && !text.contains("\"type\":\"custom-title\"") {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        let field = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_string);
        match record.get("type").and_then(Value::as_str) {
            Some("custom-title") => custom = field("customTitle").or(custom),
            Some("ai-title") => ai = field("aiTitle").or(ai),
            _ => {}
        }
    }
    custom.or(ai).filter(|title| !title.is_empty())
}

/// The title of the zellij pane with the number `pane` in the session `zellij`, from the
/// output of `zellij action list-panes`.
fn pane_title(zellij: &str, pane: &str) -> Option<String> {
    let listing = run_with_timeout(Command::new("zellij").args([
        "--session",
        zellij,
        "action",
        "list-panes",
    ]))?;
    let wanted = format!("terminal_{pane}");
    listing.lines().find_map(|line| {
        let (id, rest) = line.trim_start().split_once(char::is_whitespace)?;
        if id != wanted {
            return None;
        }
        let rest = rest.trim_start();
        let (_kind, title) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        Some(title.trim().to_string())
    })
}

/// Runs the command and returns its stdout; `None` if it did not start,
/// failed or did not finish in the time allowed.
///
/// The output is read while the command runs: an answer longer than the pipe holds
/// (64 KiB on Linux) would otherwise keep the command from exiting until the timeout.
/// Once the command has exited, what the pipe holds is read and the pipe is closed: a
/// helper it left running with the same output is not waited for, and nothing stays
/// behind to read from it.
pub fn run_with_timeout(command: &mut Command) -> Option<String> {
    run_until(command, Instant::now() + ZELLIJ_TIMEOUT).ok()
}

/// Why a command run with a deadline gave no output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unanswered {
    /// It could not start, failed, or wrote no text.
    Failed,
    /// It had not finished by the deadline and was killed.
    Late,
}

/// Runs `command` as [`run_with_timeout`] does, until `deadline` instead of for
/// `ZELLIJ_TIMEOUT`, and tells a command that failed from one that was late.
pub fn run_until(command: &mut Command, deadline: Instant) -> Result<String, Unanswered> {
    let (status, output) = run_to_end(command, deadline)?;
    if !status.success() {
        return Err(Unanswered::Failed);
    }
    Ok(output)
}

/// Runs `command` until `deadline` and returns how it ended and what it wrote, for a command
/// whose text is good whatever its exit code.
pub fn run_to_end(
    command: &mut Command,
    deadline: Instant,
) -> Result<(ExitStatus, String), Unanswered> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Unanswered::Failed)?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Unanswered::Failed);
    };
    let mut output = Vec::new();
    let mut open = true;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if open && !read_rest(&mut stdout, &mut output) {
                    return Err(Unanswered::Failed);
                }
                break status;
            }
            Ok(None) if Instant::now() < deadline => {
                if open {
                    open = drain(&mut stdout, &mut output, READ_STEP, deadline) != Pipe::Closed;
                } else {
                    thread::sleep(READ_STEP);
                }
            }
            waited => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match waited {
                    Ok(None) => Unanswered::Late,
                    _ => Unanswered::Failed,
                });
            }
        }
    };
    let output = String::from_utf8(output).map_err(|_| Unanswered::Failed)?;
    Ok((status, output))
}

/// How long [`run_with_timeout`] waits for output before it looks whether the command
/// has exited.
const READ_STEP: Duration = Duration::from_millis(5);
/// How long the output of a command that has exited may take to read.
const REST_WAIT: Duration = Duration::from_secs(1);

/// What [`drain`] left the pipe in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pipe {
    /// Nothing more to read for now.
    Open,
    /// At its end, or broken.
    Closed,
    /// The time ran out before the pipe was read empty.
    OutOfTime,
}

/// Reads into `output` what `pipe` holds, waiting at most `wait` for the first bytes and
/// never past `deadline`.
fn drain(pipe: &mut ChildStdout, output: &mut Vec<u8>, wait: Duration, deadline: Instant) -> Pipe {
    let mut wait = wait;
    let mut chunk = [0u8; 16 * 1024];
    loop {
        if Instant::now() >= deadline {
            return Pipe::OutOfTime;
        }
        let timeout = Timespec {
            tv_sec: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: wait.subsec_nanos().into(),
        };
        let mut fds = [PollFd::new(&*pipe, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return Pipe::Open,
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Pipe::Closed,
        }
        match pipe.read(&mut chunk) {
            Ok(0) => return Pipe::Closed,
            Ok(count) => output.extend_from_slice(&chunk[..count]),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Pipe::Closed,
        }
        wait = Duration::ZERO;
    }
}

/// Reads the rest of what a command that has exited wrote. All of it is in the pipe by
/// now, however late the caller comes, so this gets a time of its own rather than what
/// is left of the command's. `false`: the pipe was not read empty in that time, as when
/// a helper the command left keeps writing; the output is not taken as complete then.
fn read_rest(pipe: &mut ChildStdout, output: &mut Vec<u8>) -> bool {
    drain(pipe, output, Duration::ZERO, Instant::now() + REST_WAIT) != Pipe::OutOfTime
}

/// Turns the title of a pane into the name of a task: removes the spinner at the start and
/// " | project" at the end. The title of a shell (`user@host:path`), the name of the agent,
/// the name of the directory and the label the dispatcher itself put on the pane do not count
/// as the name of a task.
pub fn clean_pane_title(raw: &str, agent: &str, dir: &str) -> Option<String> {
    if panes::is_label(raw.trim()) {
        return None;
    }
    let mut title = raw.trim_start_matches(|ch: char| !ch.is_alphanumeric());
    let suffix = format!(" | {dir}");
    if !dir.is_empty()
        && let Some(head) = title.strip_suffix(suffix.as_str())
    {
        title = head;
    }
    let title = title.trim_end();
    if title.is_empty()
        || title == dir
        || title.eq_ignore_ascii_case(agent)
        || looks_like_shell_prompt(title)
    {
        return None;
    }
    Some(title.to_string())
}

/// Whether it looks like the title a shell sets: `user@host:path` without spaces.
fn looks_like_shell_prompt(title: &str) -> bool {
    if title.contains(char::is_whitespace) {
        return false;
    }
    title.split_once('@').is_some_and(|(user, rest)| {
        !user.is_empty()
            && rest
                .split_once(':')
                .is_some_and(|(host, _)| !host.is_empty())
    })
}

/// The full path to a program from `PATH`, if it is there.
pub fn which(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakeproc::FakeProc;

    #[test]
    fn a_helper_left_with_the_output_is_not_waited_for() {
        // The command exits at once; the helper it leaves holds the pipe for seconds.
        let started = Instant::now();
        let mut done = Command::new("sh");
        done.args(["-c", "echo ready; sleep 5 &"]);
        assert_eq!(run_with_timeout(&mut done).as_deref(), Some("ready\n"));
        let mut failed = Command::new("sh");
        failed.args(["-c", "sleep 5 & exit 1"]);
        assert_eq!(run_with_timeout(&mut failed), None);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn the_output_of_an_exited_command_is_read_whole_however_late() {
        // Small enough for any pipe: the command must be able to exit before it is read.
        let spawned = Command::new("sh")
            .args(["-c", "head -c 512 /dev/zero"])
            .stdout(Stdio::piped())
            .spawn();
        assert!(spawned.is_ok());
        let Ok(mut child) = spawned else {
            return;
        };
        let Some(mut pipe) = child.stdout.take() else {
            return;
        };
        // The command has exited, and the caller comes back after its own deadline.
        assert!(child.wait().is_ok_and(|status| status.success()));
        let mut output = Vec::new();
        assert_eq!(
            drain(&mut pipe, &mut output, Duration::ZERO, Instant::now()),
            Pipe::OutOfTime
        );
        assert!(read_rest(&mut pipe, &mut output));
        assert_eq!(output.len(), 512);
    }

    #[test]
    fn a_long_answer_is_read_whole() {
        // More than a pipe holds: the command must not wait for room until the timeout.
        let mut command = Command::new("sh");
        command.args(["-c", "yes 0123456789 | head -c 200000"]);
        let started = Instant::now();
        let output = run_with_timeout(&mut command).unwrap_or_default();
        assert_eq!(output.len(), 200_000);
        assert!(started.elapsed() < ZELLIJ_TIMEOUT);
    }

    #[test]
    fn a_git_directory_that_cannot_be_looked_into_is_a_repository() {
        use std::os::unix::fs::PermissionsExt;
        let outer = env::temp_dir().join(format!("disp-shut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&outer);
        let inner = outer.join("inner");
        for top in [&outer, &inner] {
            assert!(fs::create_dir_all(top.join(".git")).is_ok());
            assert!(fs::write(top.join(".git/HEAD"), "ref: refs/heads/dev\n").is_ok());
        }
        let set = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
        assert!(set(&inner.join(".git"), 0o000).is_ok());
        assert_eq!(git_toplevel(&inner), Some(inner.clone()));
        assert!(set(&inner.join(".git"), 0o755).is_ok());
        // Nobody knows whether there is one in a directory that cannot be entered.
        assert!(set(&inner, 0o000).is_ok());
        assert_eq!(git_toplevel(&inner), Some(outer.clone()));
        assert!(set(&inner, 0o755).is_ok());
        let _ = fs::remove_dir_all(&outer);
    }

    #[test]
    fn empty_git_directory_is_not_a_repository() {
        // In the repository `site`, the subdirectory `app` has an empty `.git`: git skips it.
        let root = std::env::temp_dir().join(format!("disp-empty-git-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        assert!(fs::create_dir_all(root.join("site/.git")).is_ok());
        assert!(fs::write(root.join("site/.git/HEAD"), "ref: refs/heads/docs/check\n").is_ok());
        assert!(fs::create_dir_all(root.join("site/app/.git")).is_ok());
        let found = project(&root.join("site/app").to_string_lossy());
        let _ = fs::remove_dir_all(&root);
        assert_eq!(found, ("site".to_string(), "docs/check".to_string()));
    }

    /// The app of an agent by the given variables, as [`app_place`] finds it.
    fn app(agent: &str, vars: &[(&str, &str)]) -> Option<&'static str> {
        app_place_from(agent, &|key: &str| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.to_string())
        })
    }

    #[test]
    fn app_window_is_known_by_what_started_the_agent() {
        let zellij = ("ZELLIJ_PANE_ID", "3");
        assert_eq!(
            app(
                "claude",
                &[zellij, ("CLAUDE_CODE_ENTRYPOINT", "claude-desktop")]
            ),
            Some("claude-desktop")
        );
        assert_eq!(
            app("claude", &[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop-3p")]),
            Some("claude-desktop")
        );
        assert_eq!(
            app("claude", &[("CLAUDE_CODE_ENTRYPOINT", "local-agent")]),
            Some("claude-desktop")
        );
        assert_eq!(
            app(
                "claude",
                &[zellij, ("CLAUDE_CODE_ENTRYPOINT", "claude-vscode")]
            ),
            Some("vscode")
        );
        assert_eq!(
            app(
                "codex",
                &[
                    zellij,
                    ("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "Codex Desktop")
                ]
            ),
            Some("chatgpt")
        );
        assert_eq!(
            app(
                "codex",
                &[("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "codex_work_desktop")]
            ),
            Some("chatgpt")
        );
        assert_eq!(
            app(
                "codex",
                &[("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "codex_vscode")]
            ),
            Some("vscode")
        );
    }

    #[test]
    fn terminal_agent_has_no_app_window() {
        assert_eq!(app("claude", &[("CLAUDE_CODE_ENTRYPOINT", "cli")]), None);
        assert_eq!(app("claude", &[("CLAUDE_CODE_ENTRYPOINT", "sdk-ts")]), None);
        assert_eq!(app("claude", &[]), None);
        assert_eq!(app("codex", &[]), None);
        assert_eq!(
            app(
                "codex",
                &[("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "codex_exec")]
            ),
            None
        );
        // Each agent has its own variable: the other agent's says nothing.
        assert_eq!(
            app("codex", &[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop")]),
            None
        );
        assert_eq!(
            app(
                "claude",
                &[("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "Codex Desktop")]
            ),
            None
        );
        assert_eq!(
            app("gemini", &[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop")]),
            None
        );
    }

    #[test]
    fn base_name_matches_the_utility() {
        assert_eq!(base_name("/home/rock/projects/nbx-142"), "nbx-142");
        assert_eq!(base_name("/home/rock/site-31/"), "site-31");
        assert_eq!(base_name("/"), "/");
        assert_eq!(base_name(""), "");
    }

    #[test]
    fn rename_wins_over_generated_title() {
        let data = concat!(
            "{\"type\":\"user\",\"message\":\"x\"}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"Релиз 1.4 \\\"mac\\\"\",\"sessionId\":\"x\"}\n",
            "{\"type\":\"ai-title\",\"aiTitle\":\"Сборка и подпись macOS-билда\",\"sessionId\":\"x\"}\n",
        );
        assert_eq!(
            scan_titles(data.as_bytes()).as_deref(),
            Some("Релиз 1.4 \"mac\"")
        );
        let only_ai =
            "{\"type\":\"ai-title\",\"aiTitle\":\"Графика в Zellij\",\"sessionId\":\"x\"}\n";
        assert_eq!(
            scan_titles(only_ai.as_bytes()).as_deref(),
            Some("Графика в Zellij")
        );
        assert_eq!(scan_titles(b"{\"type\":\"user\"}\n"), None);
    }

    #[test]
    fn pane_title_is_cleaned() {
        assert_eq!(
            clean_pane_title("⠙ Починить импорт цен | site-31", "codex", "site-31").as_deref(),
            Some("Починить импорт цен")
        );
        assert_eq!(
            clean_pane_title(
                "Запустить систему за 21 сентября | trading-system",
                "codex",
                "trading-system"
            )
            .as_deref(),
            Some("Запустить систему за 21 сентября")
        );
        assert_eq!(
            clean_pane_title("rock@omnibook3:~/projects", "codex", "projects"),
            None
        );
        assert_eq!(clean_pane_title("Codex", "codex", "site-31"), None);
        assert_eq!(clean_pane_title("site-31", "codex", "site-31"), None);
        // A label of the dispatcher is not a title from the agent.
        assert_eq!(
            clean_pane_title("#3 Починить импорт цен", "gemini", "site-31"),
            None
        );
    }

    #[test]
    fn written_file_is_taken_from_the_tool_event() {
        let event = |value: Value| value.as_object().cloned().unwrap_or_default();
        let write = event(serde_json::json!({
            "tool_name": "Write",
            "tool_input": {"file_path": "/work/tools/disp/src/main.rs", "content": "x"}
        }));
        assert_eq!(
            written_path(&write, "/work/tools"),
            Some(PathBuf::from("/work/tools/disp/src/main.rs"))
        );
        // Codex: the path is inside the text of the edit, possibly relative.
        let patch = event(serde_json::json!({
            "tool_name": "apply_patch",
            "tool_input": {"command": "*** Begin Patch\n*** Add File: newproj/src/a.txt\n+hi\n*** End Patch"}
        }));
        assert_eq!(
            written_path(&patch, "/work/tools"),
            Some(PathBuf::from("/work/tools/newproj/src/a.txt"))
        );
        let update = serde_json::json!([
            "apply_patch",
            "*** Begin Patch\n*** Update File: /abs/b.rs\n"
        ]);
        assert_eq!(patched_file(&update).as_deref(), Some("/abs/b.rs"));
        // Reads and shell commands do not give away a project.
        let read = event(serde_json::json!({
            "tool_name": "Read", "tool_input": {"file_path": "/work/other/README.md"}
        }));
        assert_eq!(written_path(&read, "/work/tools"), None);
        let shell = event(serde_json::json!({
            "tool_name": "Bash", "tool_input": {"command": "cat other/README.md"}
        }));
        assert_eq!(written_path(&shell, "/work/tools"), None);
    }

    #[test]
    fn project_is_the_marked_directory_or_the_nearest_one() {
        let root = std::env::temp_dir().join(format!("disp-subproject-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let disp = root.join("tools/model_dispatcher");
        assert!(fs::create_dir_all(disp.join("crates/core/src")).is_ok());
        assert!(fs::write(disp.join("Cargo.toml"), "").is_ok());
        assert!(fs::write(disp.join("crates/core/Cargo.toml"), "").is_ok());
        let web = root.join("soft/cosmo/web");
        assert!(fs::create_dir_all(web.join(".git")).is_ok());
        assert!(fs::write(root.join("soft/Makefile"), "").is_ok());
        let path = |dir: &Path| Some(dir.to_string_lossy().into_owned());
        let find = |file: &Path, known: Option<&Path>| subproject(&root, file, false, known);

        // A manifest: the project is the directory with one nearest to the launch directory,
        // not a nested package.
        assert_eq!(
            find(&disp.join("crates/core/src/lib.rs"), None),
            path(&disp)
        );
        assert_eq!(
            subproject(&root, &disp.join("src"), true, None),
            path(&disp)
        );
        // A repository outweighs a manifest in the directory above it.
        assert_eq!(find(&web.join("src/app.ts"), None), path(&web));

        // No marks: the directory nearest to the file; service ones such as `src` do not
        // count.
        let gfx = root.join("tools/term-gfx");
        assert_eq!(find(&gfx.join("gfx.py"), None), path(&gfx));
        assert_eq!(
            find(&root.join("newproj/src/hello.txt"), None),
            path(&root.join("newproj"))
        );
        assert_eq!(subproject(&root, &gfx, true, None), path(&gfx));
        // Such a guess does not override a known project while the agent writes in it or
        // above it.
        let newproj = root.join("newproj");
        assert_eq!(
            find(&newproj.join("src/app/models/user.py"), Some(&newproj)),
            None
        );
        assert_eq!(find(&root.join("tools/notes.md"), Some(&gfx)), None);
        // A mark of a project does override it: the agent moved to a real project.
        assert_eq!(find(&disp.join("src/main.rs"), Some(&gfx)), path(&disp));

        // A file right in the launch directory, the launch directory itself and the paths
        // outside it are not a project.
        assert_eq!(find(&root.join("README.md"), None), None);
        assert_eq!(subproject(&root, &root, true, None), None);
        assert_eq!(find(Path::new("/tmp/scratch/x.rs"), None), None);
        assert_eq!(find(&root.join("../elsewhere/x.rs"), None), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hook_host_tells_the_codex_daemon_from_the_editor() {
        let proc = FakeProc::new("daemon");
        let daemon = "/home/u/.codex/packages/app-server-daemon/bin/codex";
        proc.add(
            100,
            1,
            &[daemon, "app-server", "--listen", "unix"],
            "/w",
            &[],
        );
        proc.add(200, 100, &["sh", "-c", "disp hook codex"], "/w", &[]);
        proc.add(300, 200, &["disp", "hook", "codex"], "/w", &[]);
        // A Claude Code hook: the parent is the agent itself.
        proc.add(400, 1, &["claude"], "/w", &[]);
        proc.add(500, 400, &["disp", "hook", "claude"], "/w", &[]);
        // The server of the VS Code extension: it has its own copy of Codex in the directory
        // of the extension.
        let editor = "/home/u/.vscode/extensions/openai.chatgpt-26.1111.21308-linux-x64/bin/linux-x86_64/codex";
        proc.add(600, 1, &[editor, "app-server"], "/home/u", &[]);
        proc.add(700, 600, &["sh", "-c", "disp hook codex"], "/w", &[]);
        proc.add(800, 700, &["disp", "hook", "codex"], "/w", &[]);
        assert_eq!(codex_host_in(&proc.root, 300), CodexHost::Daemon);
        assert_eq!(codex_host_in(&proc.root, 500), CodexHost::Agent);
        assert_eq!(codex_host_in(&proc.root, 800), CodexHost::Editor);
    }

    #[test]
    fn editor_extension_is_found_by_its_directory() {
        assert!(in_editor_extension(
            "/home/vscode/.vscode-server/extensions/openai.chatgpt-26.1111.21308-linux-x64/bin/linux-x86_64/codex"
        ));
        assert!(in_editor_extension(
            "/home/u/.cursor/extensions/openai.chatgpt-1.0.0/bin/codex"
        ));
        assert!(!in_editor_extension(
            "/home/u/.codex/packages/app-server-daemon/bin/codex"
        ));
        assert!(!in_editor_extension(
            "/home/u/.npm-global/lib/node_modules/@openai/codex/bin/codex"
        ));
        assert!(!in_editor_extension("/home/u/extensions/codex"));
    }

    #[test]
    fn codex_place_comes_from_its_interface_process() {
        let proc = FakeProc::new("place");
        let tui = "/home/u/node_modules/@openai/codex-linux-x64/vendor/bin/codex";
        let dev3 = ["ZELLIJ=0", "ZELLIJ_SESSION_NAME=dev", "ZELLIJ_PANE_ID=3"];
        // The background process with the environment of the first pane does not count.
        proc.add(10, 1, &[tui, "app-server"], "/w/site", &dev3);
        proc.add(
            20,
            1,
            &["node", "/home/u/.npm-global/bin/codex"],
            "/w/site",
            &["ZELLIJ=0", "ZELLIJ_SESSION_NAME=dev", "ZELLIJ_PANE_ID=7"],
        );
        proc.add(
            21,
            20,
            &[tui],
            "/w/site",
            &["ZELLIJ=0", "ZELLIJ_SESSION_NAME=dev", "ZELLIJ_PANE_ID=7"],
        );
        proc.add(30, 1, &[tui, "resume"], "/w/other", &dev3);
        proc.add(
            40,
            1,
            &["systemd-inhibit", "--who", "codex"],
            "/w/site",
            &[],
        );
        assert_eq!(
            codex_place_in(&proc.root, "/w/site", None).as_deref(),
            Some("zellij:dev#7")
        );
        assert_eq!(
            codex_place_in(&proc.root, "/w/other", None).as_deref(),
            Some("zellij:dev#3")
        );
        assert_eq!(codex_place_in(&proc.root, "/w/none", None), None);

        // Two Codex interfaces in one directory: no guessing, except for the place already
        // known.
        proc.add(50, 1, &[tui], "/w/other", &["TERM_PROGRAM=vscode"]);
        assert_eq!(codex_place_in(&proc.root, "/w/other", None), None);
        assert_eq!(
            codex_place_in(&proc.root, "/w/other", Some("vscode")).as_deref(),
            Some("vscode")
        );
        assert_eq!(
            codex_place_in(&proc.root, "/w/other", Some("zellij:dev#9")),
            None
        );
    }

    #[test]
    fn hook_from_a_claude_spare_is_recognised() {
        let proc = FakeProc::new("spare");
        let sock = "/tmp/cc-daemon-1000/ab/spare/82b1.claim.sock";
        proc.add(
            100,
            1,
            &["claude", "bg-spare", "--bg-spare", sock],
            "/w",
            &[],
        );
        proc.add(200, 100, &["sh", "-c", "disp hook claude"], "/w", &[]);
        proc.add(300, 200, &["disp", "hook", "claude"], "/w", &[]);
        proc.add(400, 1, &["claude", "--resume"], "/w", &[]);
        proc.add(500, 400, &["disp", "hook", "claude"], "/w", &[]);
        assert!(ancestor_in(&proc.root, 300, is_claude_spare).is_some());
        assert!(ancestor_in(&proc.root, 500, is_claude_spare).is_none());
    }

    #[test]
    fn continued_conversation_is_read_from_the_end_of_the_transcript() {
        let transcript =
            std::env::temp_dir().join(format!("disp-continued-{}", std::process::id()));
        let head = concat!(
            "{\"type\":\"user\",\"cwd\":\"/w\",\"message\":\"continued-in\"}\n",
            "{\"type\":\"system\",\"content\":\"Backgrounding after the current tool finishes…\"}\n",
        );
        assert!(fs::write(&transcript, head).is_ok());
        assert_eq!(claude_continued_in(&transcript), None);
        let last = concat!(
            "{\"type\":\"continued-in\",\"timestamp\":\"2026-11-18T16:35:42.899Z\",",
            "\"sessionId\":\"cf2731ff\",\"continuedInSessionId\":\"f2331f64\"}\n",
        );
        assert!(fs::write(&transcript, format!("{head}{last}")).is_ok());
        assert_eq!(
            claude_continued_in(&transcript).as_deref(),
            Some("f2331f64")
        );
        // Service records after the hand-over do not get in its way, but a new turn in the
        // old session does.
        let cost = "{\"type\":\"cost-state\",\"total\":1}\n";
        assert!(fs::write(&transcript, format!("{head}{last}{cost}")).is_ok());
        assert_eq!(
            claude_continued_in(&transcript).as_deref(),
            Some("f2331f64")
        );
        let again = "{\"type\":\"user\",\"message\":\"ещё\"}\n";
        assert!(fs::write(&transcript, format!("{head}{last}{again}")).is_ok());
        assert_eq!(claude_continued_in(&transcript), None);
        let _ = fs::remove_file(&transcript);
        assert_eq!(claude_continued_in(&transcript), None);
    }

    #[test]
    fn launch_dir_is_read_from_the_start_of_the_transcript() {
        let transcript =
            std::env::temp_dir().join(format!("disp-transcript-{}", std::process::id()));
        let lines = concat!(
            "{\"type\":\"summary\",\"summary\":\"без каталога\"}\n",
            "{\"type\":\"user\",\"cwd\":\"/home/rock/projects/tools\",\"message\":\"x\"}\n",
            "{\"type\":\"assistant\",\"cwd\":\"/tmp/scratchpad\",\"message\":\"y\"}\n",
        );
        assert!(fs::write(&transcript, lines).is_ok());
        assert_eq!(
            transcript_first_cwd(&transcript).as_deref(),
            Some("/home/rock/projects/tools")
        );
        let _ = fs::remove_file(&transcript);
        assert_eq!(transcript_first_cwd(&transcript), None);
        // Not Claude Code: the launch directory is the directory of the event.
        assert_eq!(
            launch_dir("codex", "", "/home/rock/site-31"),
            "/home/rock/site-31"
        );
    }

    #[test]
    fn codex_title_comes_from_its_session_index() {
        let index = std::env::temp_dir().join(format!("disp-codex-index-{}", std::process::id()));
        let lines = concat!(
            "{\"id\":\"s-1\",\"thread_name\":\"Старое название\",\"updated_at\":\"2026-09-24T20:22:00Z\"}\n",
            "{\"id\":\"s-10\",\"thread_name\":\"Чужая сессия\",\"updated_at\":\"2026-09-24T20:23:00Z\"}\n",
            "не JSON, но с s-1\n",
            "{\"id\":\"s-1\",\"thread_name\":\"Запустить систему за 21 сентября\",\"updated_at\":\"2026-09-24T20:24:00Z\"}\n",
            "{\"id\":\"s-2\",\"thread_name\":\"\",\"updated_at\":\"2026-09-24T20:25:00Z\"}\n",
        );
        assert!(fs::write(&index, lines).is_ok());
        assert_eq!(
            codex_title(&index, "s-1").as_deref(),
            Some("Запустить систему за 21 сентября")
        );
        assert_eq!(codex_title(&index, "s-10").as_deref(), Some("Чужая сессия"));
        assert_eq!(codex_title(&index, "s-2"), None);
        assert_eq!(codex_title(&index, "s-3"), None);
        assert_eq!(codex_title(&index, ""), None);
        let _ = fs::remove_file(&index);
        assert_eq!(codex_title(&index, "s-1"), None);
    }
}
