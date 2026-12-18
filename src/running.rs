//! The programs of disp that run now, and their versions.
//!
//! A process that was running when its program was replaced goes on with the old version.
//! One before [`ANNOUNCES`] may change a session record without the lock and without a sign
//! that it is about to (`Store::lock`), so nothing may be typed into an agent's pane while
//! such a process runs: an installation waits for the hooks (`disp drain`), and the postman
//! types nothing.
//!
//! A program is known by its executable, not by the name it was started by: a hook or a
//! panel may be started by a link with any name. Linux tells the executable in `/proc`, also
//! of a program that has been replaced since. Elsewhere `lsof` tells the file a process runs.
//! The path `ps` tells is the one it was started by: that may lead to another file by now, or
//! nowhere. A file tells the version only when the process runs this very one, and a process
//! whose file nobody tells may be any program: the libraries `lsof` tells of do not stand in for
//! it.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::env_nonempty;
use crate::detect::{self, base_name, run_to_end, run_until};
use crate::error::{Error, Result};
use crate::t;

/// The programs that read or write the session records.
const PROGRAMS: [&str; 3] = ["disp", "disp-tray", "disp-gui"];

/// What Linux adds to the path of an executable whose file is gone or replaced.
const DELETED: &str = " (deleted)";

/// What `lsof` adds to a process whose executable the system hides from its own user: it has
/// rights of its own, as `ssh-agent` does, and no program of disp has. In `/proc` such a
/// process is passed over too.
const HIDDEN: &str = " (readlink: Permission denied)";

/// What macOS writes at the beginning of a program, unlike a library (`MH_EXECUTE`).
const MACH_PROGRAM: u32 = 2;

/// How many links are followed, as in the system itself.
const LINKS: usize = 40;

/// How long a program may take to tell its version, and `ps` to list the processes.
const ANSWER_WAIT: Duration = Duration::from_secs(3);

/// How long `lsof` may take to go through all processes.
const FILES_WAIT: Duration = Duration::from_secs(15);

/// The first build whose writers show that they wait for the lock of the state or work
/// without it (`Store::announce`).
pub const ANNOUNCES: Build = Build(0, 8, 42);

/// A version with a build number: `0.8.042`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Build(pub u32, pub u32, pub u32);

impl Build {
    /// The first version in `text`, such as the answer of `disp --version`.
    pub fn parse(text: &str) -> Option<Build> {
        text.split_whitespace().find_map(|word| {
            let mut numbers = word.split('.').map(|part| part.parse::<u32>().ok());
            let build = Build(numbers.next()??, numbers.next()??, numbers.next()??);
            numbers.next().is_none().then_some(build)
        })
    }

    /// The version of this program.
    pub fn current() -> Option<Build> {
        Build::parse(crate::VERSION)
    }
}

impl fmt::Display for Build {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{:03}", self.0, self.1, self.2)
    }
}

/// A running program of disp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// The process number.
    pub pid: u32,
    /// The name of the program: `disp`, `disp-tray` or `disp-gui`. Of a process that may be
    /// one of them, the name it was started by.
    pub name: String,
    /// Whether it is a hook, `disp hook <agent>`: it ends by itself within seconds.
    pub hook: bool,
    /// What to run to learn the version of this very process. `None` when no file is known to
    /// be the one it runs.
    exe: Option<PathBuf>,
}

impl Program {
    /// The version the process runs, as its own executable tells it. `None` when that
    /// cannot be told.
    pub fn build(&self) -> Option<Build> {
        // The window has no `--version` that only prints: its help tells the version too.
        let question = if self.name == "disp-gui" {
            "--help"
        } else {
            "--version"
        };
        let mut command = Command::new(self.exe.as_ref()?);
        let answer = run_until(command.arg(question), Instant::now() + ANSWER_WAIT).ok()?;
        Build::parse(answer.lines().next()?)
    }
}

/// The programs of disp that this user runs now, without the calling process. An error when
/// the system does not tell: no answer is not "none".
pub fn programs() -> Result<Vec<Program>> {
    // `DISP_PROC` stands in for `/proc` in tests.
    let proc = PathBuf::from(env_nonempty("DISP_PROC").unwrap_or_else(|| "/proc".to_string()));
    let mut found = if proc.join("self").exists() {
        from_proc(&proc)?
    } else {
        from_ps()?
    };
    found.retain(|program| program.pid != std::process::id());
    Ok(found)
}

/// The programs of disp whose version is before `build`, or cannot be told.
pub fn older_than(build: Build) -> Result<Vec<(Program, Option<Build>)>> {
    let mut old: Vec<_> = programs()?
        .into_iter()
        .map(|program| {
            let runs = program.build();
            (program, runs)
        })
        .filter(|(_, runs)| runs.is_none_or(|runs| runs < build))
        .collect();
    if !old.is_empty() {
        // A command that has ended before it was asked tells no version either.
        let still = programs()?;
        old.retain(|(program, _)| still.iter().any(|now| now.pid == program.pid));
    }
    Ok(old)
}

/// The programs as a person reads them: `disp 0.8.041 (11310), disp-tray ? (11324)`.
pub fn list(programs: &[(Program, Option<Build>)]) -> String {
    programs
        .iter()
        .map(|(program, build)| {
            let build = build.map_or_else(|| "?".to_string(), |build| build.to_string());
            format!("{} {build} ({})", program.name, program.pid)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The name of the disp program an executable is, if it is one.
fn program_name(exe: &Path) -> Option<String> {
    let name = base_name(&exe.to_string_lossy());
    PROGRAMS.contains(&name.as_str()).then_some(name)
}

/// The path of an executable without what Linux adds to it once the file is gone.
fn without_mark(exe: &Path) -> PathBuf {
    let path = exe.to_string_lossy();
    PathBuf::from(path.strip_suffix(DELETED).unwrap_or(&path))
}

/// The programs by the executables in `/proc`. The executable of another user's process
/// cannot be read, and such a process is not looked at.
fn from_proc(proc: &Path) -> Result<Vec<Program>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(proc)?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let link = entry.path().join("exe");
        // The process may have ended meanwhile.
        let Ok(exe) = fs::read_link(&link) else {
            continue;
        };
        let Some(name) = program_name(&without_mark(&exe)) else {
            continue;
        };
        let hook = detect::cmdline(proc, pid).get(1).map(String::as_str) == Some("hook");
        found.push(Program {
            pid,
            name,
            hook,
            exe: Some(link),
        });
    }
    Ok(found)
}

/// The programs by what `ps` and `lsof` tell. An error when they do not answer, or when a list
/// does not have this very process: then others may be missing too.
fn from_ps() -> Result<Vec<Program>> {
    let listing = ps("pid=,etime=,comm=")?;
    let commands = ps("pid=,args=")?;
    let own = std::process::id();
    let mut files = running_files(&[])?;
    if !pids(&listing).any(|pid| pid == own)
        || !pids(&commands).any(|pid| pid == own)
        || !files.contains_key(&own)
    {
        return Err(unknown());
    }
    let untold = |files: &HashMap<u32, Vec<RunningFile>>| -> Vec<u32> {
        listing
            .lines()
            .filter_map(read_process)
            .filter(|(pid, _, started_as)| {
                let files = files.get(pid).map_or(&[][..], Vec::as_slice);
                !files.iter().any(|file| tells_program(file, started_as))
            })
            .map(|(pid, ..)| pid)
            .collect()
    };
    // Those that `lsof` left out may have ended before it came to them.
    let mut untellable = HashSet::new();
    let left_out = untold(&files);
    if !left_out.is_empty() {
        files.extend(running_files(&left_out)?);
        let alive: HashSet<u32> = running(&ps("pid=,stat=")?).collect();
        untellable.extend(untold(&files).into_iter().filter(|pid| alive.contains(pid)));
    }
    let now = SystemTime::now();
    Ok(read_ps(&listing, &commands, &files, &untellable, now))
}

/// The process numbers at the beginning of the lines of a listing of `ps`.
fn pids(listing: &str) -> impl Iterator<Item = u32> {
    listing
        .lines()
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
}

/// The processes that run, from a listing `<pid> <state>`. One that has ended and waits for
/// its parent to notice (`Z`) runs nothing.
fn running(listing: &str) -> impl Iterator<Item = u32> {
    listing.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let pid = words.next()?.parse().ok()?;
        (!words.next()?.starts_with('Z')).then_some(pid)
    })
}

/// A line `<pid> <time since the start> <program>` of a listing of `ps`. A process may have been
/// started without a name.
fn read_process(line: &str) -> Option<(u32, String, String)> {
    let (pid, rest) = first_word(line)?;
    let (elapsed, started_as) = first_word(&rest).unwrap_or((rest, String::new()));
    Some((pid.parse().ok()?, elapsed, started_as))
}

/// The first word of a line and the rest of it, which may have blanks.
fn first_word(line: &str) -> Option<(String, String)> {
    let (first, rest) = line.trim().split_once(char::is_whitespace)?;
    Some((first.to_string(), rest.trim_start().to_string()))
}

/// Whether `file` tells which program a process runs that was started as `started_as`, or that
/// the system hides it. The libraries and the data of the process may be listed and its program
/// not, as when the program has been replaced since: then nobody knows what runs. A file that is
/// gone, or has been replaced, tells nothing but its name, and counts only when the process was
/// started by that name.
fn tells_program(file: &RunningFile, started_as: &str) -> bool {
    let path = file.path.to_string_lossy();
    if path.ends_with(HIDDEN) {
        return true;
    }
    if !file.path.is_absolute() || file.number.is_none() {
        return false;
    }
    let name = base_name(&without_mark(&file.path).to_string_lossy());
    // A login shell is started with a dash before its name.
    let started_as = base_name(started_as.strip_prefix('-').unwrap_or(started_as));
    // Linux tells only of the program itself that it is gone.
    path.ends_with(DELETED)
        || PROGRAMS.contains(&name.as_str())
        || is_program(file)
            .unwrap_or_else(|| name == started_as && !is_named_as_library(&file.path))
}

/// Whether a file is called as a library is, or lies where one does.
fn is_named_as_library(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let name = base_name(&text);
    let is_called = |end: &str| name.ends_with(end);
    let lies_in = |dir: &str| text.contains(dir);
    is_called(".so")
        || is_called(".dylib")
        || name.contains(".so.")
        // A framework may have a program of its own inside.
        || ((lies_in(".framework/") || lies_in(".bundle/")) && !lies_in(".app/Contents/MacOS/"))
}

/// Whether the file is a program by the way it begins, and not a library. `None` when it cannot be
/// read, when another file is in its place, or when it is neither, as a script is not. macOS lists all that a process has mapped to run, and
/// tells in each file what it is. Linux lists only the program, but its libraries begin as programs
/// do, so their names count.
fn is_program(runs: &RunningFile) -> Option<bool> {
    let path = runs.path.as_path();
    // Opening a pipe would wait for somebody to write into it.
    fs::metadata(path).ok().filter(fs::Metadata::is_file)?;
    let file = File::open(path).ok()?;
    file.metadata().ok().filter(|meta| runs.is(meta))?;
    let read = |at: u64| {
        let mut bytes = [0; 4];
        file.read_exact_at(&mut bytes, at).map(|()| bytes).ok()
    };
    let is_mach = |at: u64| match read(at) {
        Some([0xce | 0xcf, 0xfa, 0xed, 0xfe]) => {
            Some(read(at + 12).map(u32::from_le_bytes) == Some(MACH_PROGRAM))
        }
        _ => None,
    };
    match read(0)? {
        [0x7f, b'E', b'L', b'F'] => Some(!is_named_as_library(path)),
        // The same program for several processors: the first one tells what all are.
        [0xca, 0xfe, 0xba, 0xbe] => is_mach(u32::from_be_bytes(read(16)?).into()),
        [0xca, 0xfe, 0xba, 0xbf] => {
            let half = |at| read(at).map(|bytes| u64::from(u32::from_be_bytes(bytes)));
            is_mach(half(16)? << 32 | half(20)?)
        }
        _ => is_mach(0),
    }
}

/// Whether `path` still leads where it led at the moment `at`: no link on the way and not the
/// file itself has been made, moved or written since. The moment is known to the second.
fn leads_there_since(path: &Path, at: SystemTime) -> bool {
    let Some(at) = at
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|at| i64::try_from(at.as_secs()).ok())
    else {
        return false;
    };
    let unchanged = |meta: &fs::Metadata| meta.ctime() + 1 < at;
    let mut links = 0;
    let mut here = PathBuf::from("/");
    let mut rest = path.to_path_buf();
    if !rest.is_absolute() {
        return false;
    }
    loop {
        let mut parts = rest.components();
        let Some(part) = parts.next() else {
            return fs::symlink_metadata(&here)
                .is_ok_and(|meta| meta.is_file() && unchanged(&meta));
        };
        let left = parts.as_path().to_path_buf();
        // An absolute target begins at the root again, and `..` leads up from a real directory.
        let next = match part {
            Component::ParentDir => here.parent().unwrap_or(&here).to_path_buf(),
            part => here.join(part),
        };
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.is_symlink() => {
                links += 1;
                let Ok(target) = fs::read_link(&next) else {
                    return false;
                };
                if links > LINKS || !unchanged(&meta) {
                    return false;
                }
                rest = target.join(left);
            }
            Ok(_) => (here, rest) = (next, left),
            Err(_) => return false,
        }
    }
}

/// A file a process runs, as `lsof` tells it: on macOS its libraries are such files too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RunningFile {
    path: PathBuf,
    device: Option<u64>,
    number: Option<u64>,
}

impl RunningFile {
    /// Whether `meta` is of this very file, by its device and number. Its path is not enough:
    /// another file may have been put there since.
    fn is(&self, meta: &fs::Metadata) -> bool {
        self.device == Some(meta.dev()) && self.number == Some(meta.ino())
    }
}

/// The files the processes `pids` run, or all processes when none are named, by process number.
/// `lsof` ends with an error also when it only had to leave something out, so its exit code
/// tells nothing.
fn running_files(pids: &[u32]) -> Result<HashMap<u32, Vec<RunningFile>>> {
    // On macOS it lies outside the `PATH` of a service.
    let lsof = detect::which("lsof").unwrap_or_else(|| PathBuf::from("/usr/sbin/lsof"));
    let mut command = Command::new(lsof);
    command.args(["-d", "txt", "-F", "pfDin"]);
    // Its remarks are read too.
    command.env("LC_ALL", "C");
    if !pids.is_empty() {
        let pids: Vec<String> = pids.iter().map(u32::to_string).collect();
        command.args(["-a", "-p", &pids.join(",")]);
    }
    run_to_end(&mut command, Instant::now() + FILES_WAIT)
        .map(|(_, listing)| read_lsof(&listing))
        .map_err(|_| unknown())
}

/// Reads a listing of `lsof -F pfDin`: a line `p…` begins a process, `f…` a file of it; `D0x…`
/// is the device of the file, `i…` its number and `n…` its path.
fn read_lsof(listing: &str) -> HashMap<u32, Vec<RunningFile>> {
    let mut found: HashMap<u32, Vec<RunningFile>> = HashMap::new();
    let mut pid = None;
    for line in listing.lines() {
        let Some((field, text)) = line.split_at_checked(1) else {
            continue;
        };
        if field == "p" {
            pid = text.parse().ok();
        }
        let Some(files) = pid.map(|pid| found.entry(pid).or_default()) else {
            continue;
        };
        match (field, files.last_mut()) {
            ("f", _) => files.push(RunningFile::default()),
            ("D", Some(file)) => {
                file.device = u64::from_str_radix(text.trim_start_matches("0x"), 16).ok();
            }
            ("i", Some(file)) => file.number = text.parse().ok(),
            ("n", Some(file)) => file.path = PathBuf::from(text),
            _ => {}
        }
    }
    found
}

/// `ps` with the given columns, for all processes of this user.
fn ps(columns: &str) -> Result<String> {
    run_until(
        Command::new("ps").args(["-x", "-ww", "-o", columns]),
        Instant::now() + ANSWER_WAIT,
    )
    .map_err(|_| unknown())
}

/// The error for a system that does not list its processes.
fn unknown() -> Error {
    Error::Msg(
        t!(
            "the system does not list the processes",
            "система не выдаёт список процессов",
            "система не видає список процесів"
        )
        .to_string(),
    )
}

/// The programs from two listings of `ps`, `<pid> <time since the start> <program>` and
/// `<pid> <command line>`, taken at the moment `now`, and the files the processes run. Nobody
/// knows what those in `unknown` run: each may be a program of disp, whatever its name, unless
/// the path it was started by has led to another one all the time.
fn read_ps(
    listing: &str,
    commands: &str,
    files: &HashMap<u32, Vec<RunningFile>>,
    unknown: &HashSet<u32>,
    now: SystemTime,
) -> Vec<Program> {
    listing
        .lines()
        .filter_map(|line| {
            let (pid, elapsed, started_as) = read_process(line)?;
            let runs = files.get(&pid).map_or(&[][..], Vec::as_slice);
            // A link with another name leads to the program, if it is still there.
            let path = PathBuf::from(&started_as);
            let resolved = fs::canonicalize(&path).ok().filter(|_| path.is_absolute());
            let paths = || {
                let runs = runs.iter().map(|file| file.path.as_path());
                runs.chain(resolved.as_deref())
            };
            let started =
                seconds(&elapsed).and_then(|secs| now.checked_sub(Duration::from_secs(secs)));
            let may_be_any = || {
                unknown.contains(&pid)
                    && !started.is_some_and(|started| leads_there_since(&path, started))
            };
            let name = paths()
                .chain([path.as_path()])
                .find_map(|path| program_name(&without_mark(path)))
                .or_else(|| may_be_any().then(|| base_name(&started_as)))?;
            let command = commands
                .lines()
                .filter_map(first_word)
                .find_map(|(at, command)| (at == pid.to_string()).then_some(command))
                .unwrap_or_default();
            let exe = paths()
                .filter(|path| program_name(path).as_ref() == Some(&name))
                .find(|path| started.is_some_and(|started| is_run(path, runs, started)))
                .map(Path::to_path_buf);
            Some(Program {
                pid,
                name,
                hook: is_hook(&command),
                exe,
            })
        })
        .collect()
}

/// Whether a command line of a disp program is that of a hook, `<program> hook <agent>
/// [<event>]`. The program may have blanks in its path, so the words are counted from the
/// end.
fn is_hook(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().rev().take(3).collect();
    words.get(1) == Some(&"hook") || words.get(2) == Some(&"hook")
}

/// Whether the file at `exe` is one of those the process runs, and has not been written since the
/// process `started`.
fn is_run(exe: &Path, runs: &[RunningFile], started: SystemTime) -> bool {
    fs::metadata(exe).is_ok_and(|meta| {
        runs.iter().any(|file| file.is(&meta))
            && meta.modified().is_ok_and(|written| written < started)
    })
}

/// The time since the start of a process as `ps` tells it, `[[days-]hours:]minutes:seconds`.
fn seconds(elapsed: &str) -> Option<u64> {
    let (days, clock) = match elapsed.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, elapsed),
    };
    clock
        .split(':')
        .try_fold(0u64, |sum, part| Some(sum * 60 + part.parse::<u64>().ok()?))
        .map(|secs| days * 86_400 + secs)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::thread;

    use super::*;
    use crate::fakeproc::FakeProc;

    /// Makes `path` a program that answers `answer`.
    fn script(path: &Path, answer: &str) {
        assert!(fs::write(path, format!("#!/bin/sh\necho '{answer}'\n")).is_ok());
        assert!(fs::set_permissions(path, fs::Permissions::from_mode(0o755)).is_ok());
    }

    #[test]
    fn a_version_is_found_in_the_answer_of_a_program() {
        assert_eq!(Build::parse("disp 0.8.041"), Some(Build(0, 8, 41)));
        assert_eq!(
            Build::parse("disp-gui 0.8.042 — graphical shell"),
            Some(Build(0, 8, 42))
        );
        assert_eq!(Build::parse("disp 0.8"), None);
        assert_eq!(Build::parse("disp 0.8.1.2"), None);
        assert_eq!(Build::parse(""), None);
        assert!(Build(0, 8, 41) < ANNOUNCES && Build(0, 9, 0) > ANNOUNCES);
        assert_eq!(Build(0, 8, 41).to_string(), "0.8.041");
        assert!(Build::current().is_some_and(|build| build >= ANNOUNCES));
    }

    #[test]
    fn a_program_is_known_by_its_executable_whatever_started_it() {
        let proc = FakeProc::new("running");
        let add = |pid: u32, args: &[&str], exe: &str| {
            proc.add(pid, 1, args, "/", &[]);
            assert!(symlink(exe, proc.root.join(pid.to_string()).join("exe")).is_ok());
        };
        add(10, &["/a b/my hooks", "hook", "somebody"], "/opt/disp");
        add(
            11,
            &["disp", "hook", "claude", "Stop"],
            "/opt/disp (deleted)",
        );
        add(12, &["/a b/panel", "watch"], "/opt/disp (deleted)");
        add(13, &["disp-tray", "--detached-child"], "/opt/disp-tray");
        // Names alone tell nothing: an editor, another program, a process without its
        // executable.
        add(14, &["vim", "disp", "hook"], "/usr/bin/vim");
        add(15, &["disp", "hook", "claude"], "/usr/bin/display");
        proc.add(16, 1, &["disp", "hook", "claude"], "/", &[]);
        let mut found: Vec<_> = from_proc(&proc.root)
            .unwrap_or_default()
            .into_iter()
            .map(|program| (program.pid, program.name, program.hook))
            .collect();
        found.sort();
        let disp = |pid, hook| (pid, "disp".to_string(), hook);
        assert_eq!(
            found,
            [
                disp(10, true),
                disp(11, true),
                disp(12, false),
                (13, "disp-tray".to_string(), false)
            ]
        );
    }

    #[test]
    fn the_version_comes_from_the_process_itself() {
        let proc = FakeProc::new("versions");
        let bin = proc.root.join("bin");
        assert!(fs::create_dir_all(&bin).is_ok());
        for (pid, name, answer) in [
            (20, "old", "disp 0.8.041"),
            (21, "new", "disp 0.8.042"),
            (22, "mute", "what?"),
        ] {
            let dir = bin.join(name);
            assert!(fs::create_dir_all(&dir).is_ok());
            script(&dir.join("disp"), answer);
            proc.add(pid, 1, &["disp", "watch"], "/", &[]);
            let link = proc.root.join(pid.to_string()).join("exe");
            assert!(symlink(dir.join("disp"), link).is_ok());
        }
        let mut builds: Vec<_> = from_proc(&proc.root)
            .unwrap_or_default()
            .iter()
            .map(|program| (program.pid, program.build()))
            .collect();
        builds.sort();
        assert_eq!(
            builds,
            [
                (20, Some(Build(0, 8, 41))),
                (21, Some(Build(0, 8, 42))),
                (22, None)
            ]
        );
    }

    #[test]
    fn without_proc_the_path_from_ps_is_followed() {
        let dir = std::env::temp_dir().join(format!("disp-ps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(fs::create_dir_all(dir.join("My Apps")).is_ok());
        let exe = dir.join("disp");
        script(&exe, "disp 0.8.043");
        let link = dir.join("My Apps/dispatch panel");
        assert!(symlink(&exe, &link).is_ok());
        let link = link.display();
        let gone = dir.join("gone/disp");
        let gone = gone.display();
        script(&dir.join("vim"), "vim");
        let editor = dir.join("editor");
        assert!(symlink(dir.join("vim"), &editor).is_ok());
        let editor = editor.display();
        let later = SystemTime::now() + Duration::from_secs(100);
        let listing = format!(
            "  30    00:50 {link}\n  31 01-00:00:00 {link}\n  32 00:01 /Users/u/My Apps/disp-gui\n\
             33 00:01 vim\n  34 00:01 disp\n  35 00:01 {gone}\n  36 00:50 /gone/panel\n\
             37 00:50 panel\n  38 00:50 panel\n  39 00:50 /gone/my panel\n\
             40 00:50 {editor}\n  41 01-00:00:00 {editor}\n"
        );
        let commands = format!(
            "  30 {link} hook somebody Stop\n  31 {link} watch\n  32 /Users/u/My Apps/disp-gui\n\
             33 vim disp hook claude\n  34 disp hook claude\n  35 {gone} watch\n\
             36 /gone/panel watch\n  37 panel\n  38 panel\n  39 /gone/my panel watch\n\
             40 {editor}\n  41 {editor}\n"
        );
        let runs = |path: &Path| RunningFile {
            path: path.to_path_buf(),
            device: fs::metadata(&exe).ok().map(|meta| meta.dev()),
            number: fs::metadata(&exe).ok().map(|meta| meta.ino()),
        };
        let mut files = HashMap::from([
            (30, vec![runs(&exe)]),
            (31, vec![runs(&exe)]),
            // Started by a link that is gone: the file itself tells.
            (36, vec![runs(Path::new("/usr/lib/dyld")), runs(&exe)]),
            // The file is gone, or another one is in its place.
            (37, vec![runs(Path::new("/opt/disp-tray (deleted)"))]),
        ]);
        let other = RunningFile {
            number: Some(0),
            ..runs(&exe)
        };
        files.insert(38, vec![other]);
        let unknown = HashSet::from([30, 39, 40, 41]);
        let found = read_ps(&listing, &commands, &files, &unknown, later);
        let seen: Vec<_> = found
            .iter()
            .map(|program| (program.pid, program.name.as_str(), program.hook))
            .collect();
        assert_eq!(
            seen,
            [
                (30, "disp", true),
                (31, "disp", false),
                (32, "disp-gui", false),
                (34, "disp", true),
                (35, "disp", false),
                (36, "disp", false),
                (37, "disp-tray", false),
                (38, "disp", false),
                // Nobody tells what it runs, and the path does only when it has not been changed
                // since the start.
                (39, "my panel", false),
                (41, "editor", false),
            ]
        );
        // The version is told only by a file the process is known to run, and only when it
        // has not been written since the start.
        let known: Vec<_> = found
            .iter()
            .filter(|program| program.build() == Some(Build(0, 8, 43)))
            .map(|program| program.pid)
            .collect();
        assert_eq!(known, [30, 36]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_files_of_a_process_are_read() {
        let found =
            read_lsof("p30\nftxt\nD0x10302\ni738503\nn/opt/my disp\nftxt\nn/lib\np31\nfcwd\n");
        let files = &found[&30];
        assert_eq!(files[0].path, Path::new("/opt/my disp"));
        assert_eq!(
            (files[0].device, files[0].number),
            (Some(0x10302), Some(738_503))
        );
        assert_eq!((files[1].device, files[1].number), (None, None));
        assert!(found.contains_key(&31) && read_lsof("ftxt\nn/lib\n").is_empty());
        let is_told = |found: &HashMap<u32, Vec<RunningFile>>, pid: u32| {
            let files = found.get(&pid).map_or(&[][..], Vec::as_slice);
            files
                .iter()
                .any(|file| tells_program(file, "/gone/my disp"))
        };
        assert!(is_told(&found, 30) && !is_told(&found, 31));
        let unread = read_lsof(
            "p32\nftxt\nn/proc/32/exe (readlink: Permission denied)\np33\np34\nftxt\n\
             n/proc/34/exe (readlink: No such file or directory)\n",
        );
        assert!(is_told(&unread, 32));
        assert!((33..36).all(|pid| !is_told(&unread, pid)));
    }

    #[test]
    fn a_library_does_not_tell_which_program_runs() {
        let dir = std::env::temp_dir().join(format!("disp-images-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(fs::create_dir_all(&dir).is_ok());
        // What macOS writes: the mark, the processor, its variant and what the file is.
        let mach = |kind: u8| {
            [
                0xcf, 0xfa, 0xed, 0xfe, 12, 0, 0, 1, 0, 0, 0, 0, kind, 0, 0, 0,
            ]
        };
        let several = |mark: u8, place: &[u8], kind: u8| {
            let mut text = vec![0xca, 0xfe, 0xba, mark, 0, 0, 0, 1, 1, 0, 0, 12, 0, 0, 0, 0];
            text.extend(place);
            text.resize(64, 0);
            text.extend(mach(kind));
            text
        };
        let (near, far) = ([0, 0, 0, 64], [0, 0, 0, 0, 0, 0, 0, 64]);
        let elf = b"\x7fELF\x02\x01\x01".to_vec();
        for (name, text, expected) in [
            ("tool", mach(2).to_vec(), Some(true)),
            ("libtool.dylib", mach(6).to_vec(), Some(false)),
            ("dyld", mach(7).to_vec(), Some(false)),
            ("Renderer", mach(8).to_vec(), Some(false)),
            ("both", several(0xbe, &near, 2), Some(true)),
            ("both-far", several(0xbf, &far, 2), Some(true)),
            ("Tool Framework", several(0xbe, &near, 6), Some(false)),
            ("far-framework", several(0xbf, &far, 6), Some(false)),
            ("linux", elf.clone(), Some(true)),
            ("libc.so.6", elf.clone(), Some(false)),
            ("plugin.so", elf, Some(false)),
            ("App.class", several(0xbe, &[0, 1, 0, 0], 2), None),
            ("script", b"#!/bin/sh\n".to_vec(), None),
            ("cut", vec![0xca, 0xfe, 0xba, 0xbf], None),
            ("empty", Vec::new(), None),
        ] {
            let path = dir.join(name);
            assert!(fs::write(&path, text).is_ok());
            let Ok(meta) = fs::metadata(&path) else {
                panic!("{name} is there");
            };
            let mut file = RunningFile {
                number: Some(meta.ino()),
                device: Some(meta.dev()),
                path,
            };
            assert_eq!(is_program(&file), expected, "{name}");
            let tells = |file: &RunningFile, name: &str| tells_program(file, name);
            assert_eq!(
                tells(&file, "/gone/panel"),
                expected == Some(true),
                "{name}"
            );
            // What it is counts, and only where that does not show the name the process was
            // started by.
            for started_as in [format!("/gone/{name}"), format!("-{name}")] {
                assert_eq!(tells(&file, &started_as), expected != Some(false), "{name}");
            }
            // Another file lies there now, and only the name is left to go by.
            let is_library = name.contains(".so") || name.ends_with(".dylib");
            for (device, number) in [
                (Some(meta.dev()), Some(meta.ino() + 1)),
                (Some(meta.dev() + 1), Some(meta.ino())),
                (None, Some(meta.ino())),
            ] {
                (file.device, file.number) = (device, number);
                assert_eq!(is_program(&file), None, "{name}");
                assert!(!tells(&file, "/gone/panel"), "{name}");
                assert_eq!(
                    tells(&file, &format!("/gone/{name}")),
                    !is_library,
                    "{name}"
                );
            }
            // Nobody tells which file it is.
            file.number = None;
            assert!(!tells(&file, &format!("/gone/{name}")), "{name}");
        }
        let directory = RunningFile {
            path: dir.clone(),
            ..RunningFile::default()
        };
        assert_eq!(is_program(&directory), None);
        // Files that are gone, of a process that was started by another name or by this one.
        for (path, by_another, by_this) in [
            ("My Apps/disp", true, true),
            ("opt/libc.so.6 (deleted)", true, true),
            ("opt/node", false, true),
            ("claude/versions/2.1.346", false, true),
            ("Tool.framework/Tool.app/Contents/MacOS/Tool", false, true),
            ("Tool.framework/Versions/A/Tool", false, false),
            ("Viewer.bundle/Contents/MacOS/Renderer", false, false),
            ("usr/lib/libSystem.B.dylib", false, false),
            ("usr/lib/libc.so.6", false, false),
            ("usr/lib/plugin.so", false, false),
        ] {
            let file = RunningFile {
                number: Some(7),
                device: None,
                path: dir.join("gone").join(path),
            };
            assert_eq!(is_program(&file), None);
            assert_eq!(tells_program(&file, "panel"), by_another, "{path}");
            let name = base_name(&without_mark(&file.path).to_string_lossy());
            assert_eq!(tells_program(&file, &name), by_this, "{path}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_leads_there_only_while_nothing_on_the_way_has_changed() {
        let dir = std::env::temp_dir().join(format!("disp-leads-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(fs::create_dir_all(dir.join("v1/bin")).is_ok());
        script(&dir.join("v1/bin/tool"), "");
        // `panel` leads through `now`, a link in the middle of the way.
        assert!(symlink("v1", dir.join("now")).is_ok());
        assert!(symlink("now/../now/bin/tool", dir.join("panel")).is_ok());
        assert!(symlink("loop", dir.join("loop")).is_ok());
        let after = SystemTime::now() + Duration::from_secs(10);
        let before = SystemTime::now() - Duration::from_secs(10);
        for name in ["v1/bin/tool", "now/bin/tool", "panel"] {
            assert!(leads_there_since(&dir.join(name), after), "{name}");
            assert!(!leads_there_since(&dir.join(name), before), "{name}");
        }
        for name in ["gone", "loop", "now", "v1/bin"] {
            assert!(!leads_there_since(&dir.join(name), after), "{name}");
        }
        assert!(!leads_there_since(Path::new("tool"), after));
        // Everything but the link in the middle was there before.
        thread::sleep(Duration::from_millis(3100));
        assert!(fs::remove_file(dir.join("now")).is_ok());
        assert!(symlink("v1", dir.join("now")).is_ok());
        let start = SystemTime::now() - Duration::from_millis(200);
        assert!(leads_there_since(&dir.join("v1/bin/tool"), start));
        assert!(!leads_there_since(&dir.join("panel"), start));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_process_that_has_ended_runs_nothing() {
        let listing = "  30 Ss\n  31 Z+\n 320 R\n?\n";
        assert_eq!(running(listing).collect::<Vec<_>>(), [30, 320]);
        assert_eq!(pids(listing).collect::<Vec<_>>(), [30, 31, 320]);
        let process = |line| read_process(line).map(|(pid, _, started_as)| (pid, started_as));
        assert_eq!(
            process("  30 01-00:00:00 /a b/c "),
            Some((30, "/a b/c".to_string()))
        );
        assert_eq!(process("30 00:07 "), Some((30, String::new())));
        assert_eq!(process("30"), None);
    }

    #[test]
    fn the_time_since_the_start_is_read() {
        assert_eq!(seconds("00:07"), Some(7));
        assert_eq!(seconds("02:03:04"), Some(7384));
        assert_eq!(seconds("1-00:00:01"), Some(86_401));
        assert_eq!(seconds("?"), None);
    }
}
