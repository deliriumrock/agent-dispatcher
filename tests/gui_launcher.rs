//! The `disp gui` command: what it starts and with which parameters.
//!
//! The real disp-gui and term-everything are replaced by scripts that write their arguments
//! and the needed environment variable to a file.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// One sandbox at a time. A test writes its stub programs while another test thread may
/// be starting `disp`: the forked child then holds the stub open for writing until it
/// execs, and running that stub fails with ETXTBSY ("Text file busy").
static SERIAL: Mutex<()> = Mutex::new(());

struct Sandbox {
    dir: PathBuf,
    _serial: MutexGuard<'static, ()>,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        // A test that failed while holding the lock leaves it poisoned; the next one goes on.
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("disp-gui-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).expect("каталог песочницы");
        fs::write(dir.join("env"), "").expect("файл настроек");
        let sandbox = Sandbox {
            dir,
            _serial: serial,
        };
        sandbox.script("disp-gui");
        sandbox.script("term-everything");
        sandbox.script("disp-tray");
        sandbox
    }

    /// A script that writes its name, its arguments and the hint about the color order.
    fn script(&self, name: &str) {
        let path = self.dir.join("bin").join(name);
        let body = format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' '{name}' \"$*\" \"${{TERM_EVERYTHING_PIXEL_TYPE:-}}\" >> '{log}'\n",
            log = self.dir.join("calls.log").display()
        );
        fs::write(&path, body).expect("скрипт");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("права");
    }

    fn disp(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_disp"));
        command
            .args(args)
            // The test expectations are written in Russian.
            .env("DISP_LANG", "ru")
            .env("DISP_STATE_DIR", self.dir.join("state"))
            .env("DISP_CONFIG", self.dir.join("env"))
            .env("DISP_GUI_BIN", self.dir.join("bin/disp-gui"))
            .env("DISP_TERM_EVERYTHING", self.dir.join("bin/term-everything"))
            // The tray icon is not needed here: a test of its own checks it.
            .env("DISP_TRAY", "0")
            .env("DISP_TRAY_BIN", self.dir.join("bin/disp-tray"))
            .env_remove("DISP_GUI_SIZE")
            .env_remove("TERM_EVERYTHING_PIXEL_TYPE");
        command
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn pane_gets_the_gui_through_term_everything() {
    let sandbox = Sandbox::new("pane");
    let status = sandbox
        .disp(&["gui"])
        .env("DISP_GUI_SIZE", "800x400")
        .status()
        .expect("disp gui");
    assert!(status.success());
    let gui = sandbox.dir.join("bin/disp-gui");
    assert_eq!(
        sandbox.calls(),
        [format!(
            "term-everything|--virtual-monitor-size 800x400 -- {} --size 800x400|BGRA8",
            gui.display()
        )]
    );
}

#[test]
fn window_flag_and_missing_terminal_open_a_desktop_window() {
    let sandbox = Sandbox::new("window");
    // Test output does not go to a terminal: there is no pane size, and the window opens
    // directly.
    assert!(sandbox.disp(&["gui"]).status().expect("disp gui").success());
    let with_flag = sandbox
        .disp(&["gui", "--window"])
        .env("DISP_GUI_SIZE", "800x400")
        .status()
        .expect("disp gui --window");
    assert!(with_flag.success());
    assert_eq!(sandbox.calls(), ["disp-gui||", "disp-gui||"]);
}

#[test]
fn gui_shows_the_tray_icon_too() {
    let sandbox = Sandbox::new("tray");
    let status = sandbox
        .disp(&["gui", "--window"])
        .env_remove("DISP_TRAY")
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env_remove("SSH_CONNECTION")
        .status()
        .expect("disp gui");
    assert!(status.success());
    // The icon is started before the window, and disp waits for `disp-tray --detach`.
    assert_eq!(sandbox.calls(), ["disp-tray|--detach|", "disp-gui||"]);
}

#[test]
fn tray_icon_stays_off_when_asked_or_remote() {
    let sandbox = Sandbox::new("no-tray");
    // DISP_TRAY=0 is set in the sandbox by default.
    let off = sandbox
        .disp(&["gui", "--window"])
        .env("WAYLAND_DISPLAY", "wayland-test")
        .status()
        .expect("disp gui");
    let remote = sandbox
        .disp(&["gui", "--window"])
        .env_remove("DISP_TRAY")
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env("SSH_CONNECTION", "10.0.0.2 50000 10.0.0.1 22")
        .status()
        .expect("disp gui");
    assert!(off.success() && remote.success());
    assert_eq!(sandbox.calls(), ["disp-gui||", "disp-gui||"]);
}

#[test]
fn tray_command_starts_one_icon() {
    let sandbox = Sandbox::new("tray-cmd");
    let output = sandbox.disp(&["tray"]).output().expect("disp tray");
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("значок в трее запущен"));
    assert_eq!(sandbox.calls(), ["disp-tray|--detach|"]);
}

/// `disp tray` with the icon program `program`: the exit code, stdout and stderr.
fn tray_with(sandbox: &Sandbox, program: &std::path::Path) -> (i32, String, String) {
    let output = sandbox
        .disp(&["tray"])
        .env("DISP_TRAY_BIN", program)
        .output()
        .expect("disp tray");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn tray_launch_failures_are_reported() {
    let sandbox = Sandbox::new("tray-fail");
    // The program does not exist.
    let (code, out, err) = tray_with(&sandbox, &sandbox.dir.join("bin/no-such-program"));
    assert_eq!(code, 1, "{out}{err}");
    assert!(err.contains("не удалось запустить") && err.contains("no-such-program"), "{err}");
    // The file exists but is not executable.
    let plain = sandbox.dir.join("bin/not-executable");
    fs::write(&plain, "#!/bin/sh\nexit 0\n").expect("файл");
    let (code, out, err) = tray_with(&sandbox, &plain);
    assert_eq!(code, 1, "{out}{err}");
    assert!(!out.contains("запущен"), "{out}");
    // The program started but could not show the icon: its explanation reaches the person.
    let broken = sandbox.dir.join("bin/broken-tray");
    fs::write(&broken, "#!/bin/sh\necho 'disp-tray: нет шины D-Bus' >&2\nexit 1\n")
        .expect("скрипт");
    fs::set_permissions(&broken, fs::Permissions::from_mode(0o755)).expect("права");
    let (code, _, err) = tray_with(&sandbox, &broken);
    assert_eq!(code, 1);
    assert!(err.contains("нет шины D-Bus"), "{err}");
}

#[test]
fn tray_already_running_is_not_an_error() {
    let sandbox = Sandbox::new("tray-running");
    let running = sandbox.dir.join("bin/running-tray");
    fs::write(&running, "#!/bin/sh\nexit 3\n").expect("скрипт");
    fs::set_permissions(&running, fs::Permissions::from_mode(0o755)).expect("права");
    let (code, out, _) = tray_with(&sandbox, &running);
    assert_eq!(code, 0);
    assert!(out.contains("значок уже в трее"), "{out}");
}

#[test]
fn missing_gui_program_is_reported() {
    let sandbox = Sandbox::new("missing");
    let output = sandbox
        .disp(&["gui"])
        .env("DISP_GUI_BIN", sandbox.dir.join("bin/nothing-here"))
        .output()
        .expect("disp gui");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("не удалось запустить"));
}
