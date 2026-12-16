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
//! of a program that has been replaced since. Elsewhere `ps` tells the path the program was
//! started by, and the link is followed. That path may lead to another file by now, so it
//! tells the version only when `lsof` confirms that the process runs this very file.

use std::fmt;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use crate::config::env_nonempty;
use crate::detect::{self, base_name, run_until};
use crate::error::{Error, Result};
use crate::t;

/// The programs that read or write the session records.
const PROGRAMS: [&str; 3] = ["disp", "disp-tray", "disp-gui"];

/// What Linux adds to the path of an executable whose file is gone or replaced.
const DELETED: &str = " (deleted)";

/// How long a program may take to tell its version, and `ps` to list the processes.
const ANSWER_WAIT: Duration = Duration::from_secs(3);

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
    /// The name of the program: `disp`, `disp-tray` or `disp-gui`.
    pub name: String,
    /// Whether it is a hook, `disp hook <agent>`: it ends by itself within seconds.
    pub hook: bool,
    /// Where what the process runs can be found.
    image: Image,
}

/// Where to find what a process runs.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Image {
    /// The system keeps it under this path, also once the file is replaced.
    Kept(PathBuf),
    /// The program was started by this path, which may hold another file by now.
    StartedAs {
        path: PathBuf,
        /// When the process started, if that is known.
        started: Option<SystemTime>,
    },
}

impl Program {
    /// The version the process runs, as its own executable tells it. `None` when that
    /// cannot be told.
    pub fn build(&self) -> Option<Build> {
        let exe = match &self.image {
            Image::Kept(exe) => exe.clone(),
            Image::StartedAs { path, started } => {
                let exe = fs::canonicalize(path).ok().filter(|_| path.is_absolute())?;
                (unchanged_since(&exe, (*started)?) && runs_file(self.pid, &exe)).then_some(exe)?
            }
        };
        // The window has no `--version` that only prints: its help tells the version too.
        let question = if self.name == "disp-gui" {
            "--help"
        } else {
            "--version"
        };
        let answer = run_until(
            Command::new(exe).arg(question),
            Instant::now() + ANSWER_WAIT,
        )
        .ok()?;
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
        let exe = exe.to_string_lossy();
        let Some(name) = program_name(Path::new(exe.strip_suffix(DELETED).unwrap_or(&exe))) else {
            continue;
        };
        let hook = detect::cmdline(proc, pid).get(1).map(String::as_str) == Some("hook");
        found.push(Program {
            pid,
            name,
            hook,
            image: Image::Kept(link),
        });
    }
    Ok(found)
}

/// The programs by what `ps` tells. An error when it does not answer, or when its list does
/// not have this very process: then others may be missing too.
fn from_ps() -> Result<Vec<Program>> {
    let listing = ps("pid=,etime=,comm=")?;
    let commands = ps("pid=,args=")?;
    let own = std::process::id().to_string();
    let lists_own = |text: &str| {
        text.lines()
            .any(|line| line.split_whitespace().next() == Some(own.as_str()))
    };
    if !lists_own(&listing) || !lists_own(&commands) {
        return Err(unknown());
    }
    Ok(read_ps(&listing, &commands, SystemTime::now()))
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

/// The programs from two listings of `ps`: `<pid> <time since the start> <program>` and
/// `<pid> <command line>`, taken at the moment `now`.
fn read_ps(listing: &str, commands: &str, now: SystemTime) -> Vec<Program> {
    let field = |line: &str| {
        let line = line.trim();
        let (first, rest) = line.split_once(char::is_whitespace)?;
        Some((first.to_string(), rest.trim_start().to_string()))
    };
    listing
        .lines()
        .filter_map(|line| {
            let (pid, rest) = field(line)?;
            let (elapsed, started_as) = field(&rest)?;
            // A link with another name leads to the program.
            let path = PathBuf::from(&started_as);
            let name = fs::canonicalize(&path)
                .ok()
                .filter(|_| path.is_absolute())
                .and_then(|exe| program_name(&exe))
                .or_else(|| program_name(&path))?;
            let started =
                seconds(&elapsed).and_then(|secs| now.checked_sub(Duration::from_secs(secs)));
            let command = commands
                .lines()
                .filter_map(field)
                .find_map(|(at, command)| (at == pid).then_some(command))
                .unwrap_or_default();
            Some(Program {
                pid: pid.parse().ok()?,
                name,
                hook: is_hook(&command),
                image: Image::StartedAs { path, started },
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

/// Whether the file has not been written since the moment `started`.
fn unchanged_since(exe: &Path, started: SystemTime) -> bool {
    fs::metadata(exe)
        .and_then(|meta| meta.modified())
        .is_ok_and(|written| written < started)
}

/// Whether the process runs this very file, as `lsof` tells by its device and its number. The
/// path it was started by is not enough: a link may have been turned to another file since,
/// and a file may have been put in the place of the old one, each older than the process.
/// `false` when `lsof` does not tell.
fn runs_file(pid: u32, exe: &Path) -> bool {
    // On macOS it lies outside the `PATH` of a service.
    let lsof = detect::which("lsof").unwrap_or_else(|| PathBuf::from("/usr/sbin/lsof"));
    let pid = pid.to_string();
    let listing = run_until(
        Command::new(lsof).args(["-a", "-p", &pid, "-d", "txt", "-F", "fDi"]),
        Instant::now() + ANSWER_WAIT,
    );
    match (listing, fs::metadata(exe)) {
        (Ok(listing), Ok(file)) => lists_file(&listing, file.dev(), file.ino()),
        _ => false,
    }
}

/// Whether a listing of `lsof -F fDi` has the file with the device and the number: a line
/// `f…` begins a file, `D0x…` is its device and `i…` its number.
fn lists_file(listing: &str, device: u64, number: u64) -> bool {
    let mut on_device = false;
    listing.lines().any(|line| match line.split_at_checked(1) {
        Some(("f", _)) => {
            on_device = false;
            false
        }
        Some(("D", text)) => {
            on_device = u64::from_str_radix(text.trim_start_matches("0x"), 16) == Ok(device);
            false
        }
        Some(("i", text)) => on_device && text.parse() == Ok(number),
        _ => false,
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
        let later = SystemTime::now() + Duration::from_secs(100);
        let listing = format!(
            "  30    00:50 {link}\n  31 01-00:00:00 {link}\n  32 00:01 /Users/u/My Apps/disp-gui\n\
             33 00:01 vim\n  34 00:01 disp\n  35 00:01 {gone}\n"
        );
        let commands = format!(
            "  30 {link} hook somebody Stop\n  31 {link} watch\n  32 /Users/u/My Apps/disp-gui\n\
             33 vim disp hook claude\n  34 disp hook claude\n  35 {gone} watch\n"
        );
        let found = read_ps(&listing, &commands, later);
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
            ]
        );
        // No process runs the file here, and none of them tells its version.
        assert!(found.iter().all(|program| program.build().is_none()));
        // Which of them began after the file was written.
        let after = |program: &Program| match &program.image {
            Image::StartedAs { started, .. } => {
                started.is_some_and(|started| unchanged_since(&exe, started))
            }
            Image::Kept(_) => false,
        };
        assert!(after(&found[0]) && !after(&found[1]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_is_known_by_its_device_and_number() {
        let listing = "p30\nftxt\nD0x10302\ni738503\nftxt\nD0x26\ni12\nftxt\ni99\n";
        assert!(lists_file(listing, 0x10302, 738_503));
        assert!(lists_file(listing, 0x26, 12));
        assert!(!lists_file(listing, 0x10302, 12));
        assert!(!lists_file(listing, 0x26, 99), "its device is not told");
        assert!(!lists_file("", 0, 0));
    }

    #[test]
    fn the_time_since_the_start_is_read() {
        assert_eq!(seconds("00:07"), Some(7));
        assert_eq!(seconds("02:03:04"), Some(7384));
        assert_eq!(seconds("1-00:00:01"), Some(86_401));
        assert_eq!(seconds("?"), None);
    }
}
