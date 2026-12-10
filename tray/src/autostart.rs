//! Starting the icon at login: a `.desktop` file in `~/.config/autostart` on Linux, a
//! launchd agent in `~/Library/LaunchAgents` on macOS.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use disp::tr;

/// Name of the launchd agent and of the `.desktop` file.
const NAME: &str = "disp-tray";

/// Where the autostart file is on this system.
fn location() -> io::Result<PathBuf> {
    let home = env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other(tr!("HOME is not set", "не задан HOME", "не задано HOME")))?;
    Ok(if cfg!(target_os = "macos") {
        home.join(format!("Library/LaunchAgents/local.{NAME}.plist"))
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join(format!("autostart/{NAME}.desktop"))
    })
}

/// `disp-tray --autostart`: start the icon at login.
pub fn enable() -> u8 {
    let result = (|| -> io::Result<PathBuf> {
        let exe = env::current_exe()?.canonicalize()?;
        let path = location()?;
        let text = if cfg!(target_os = "macos") {
            // launchd agents have their own short PATH, without Homebrew: without the
            // current PATH the icon would not find zellij.
            launch_agent(&exe, &env::var("PATH").unwrap_or_default())
        } else {
            desktop_path_problem(&exe).map_or(Ok(()), |problem| Err(io::Error::other(problem)))?;
            desktop_entry(&exe)
        };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(&path, text)?;
        Ok(path)
    })();
    match result {
        Ok(path) => {
            let path = path.display();
            println!(
                "{}",
                tr!(
                    "disp-tray: the icon will start at login ({path})",
                    "disp-tray: значок будет запускаться при входе в систему ({path})",
                    "disp-tray: значок запускатиметься під час входу в систему ({path})"
                )
            );
            0
        }
        Err(err) => {
            eprintln!(
                "{}",
                tr!(
                    "disp-tray: autostart not set up: {err}",
                    "disp-tray: автозапуск не настроен: {err}",
                    "disp-tray: автозапуск не налаштовано: {err}"
                )
            );
            1
        }
    }
}

/// `disp-tray --no-autostart`: stop starting the icon at login.
pub fn disable() -> u8 {
    let path = match location() {
        Ok(path) => path,
        Err(err) => {
            eprintln!("disp-tray: {err}");
            return 1;
        }
    };
    match fs::remove_file(&path) {
        Ok(()) => {
            let path = path.display();
            println!(
                "{}",
                tr!(
                    "disp-tray: autostart removed ({path})",
                    "disp-tray: автозапуск снят ({path})",
                    "disp-tray: автозапуск знято ({path})"
                )
            );
            0
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            println!(
                "{}",
                tr!(
                    "disp-tray: autostart was not set up anyway",
                    "disp-tray: автозапуск и не был настроен",
                    "disp-tray: автозапуск і не було налаштовано"
                )
            );
            0
        }
        Err(err) => {
            let path = path.display();
            eprintln!(
                "{}",
                tr!(
                    "disp-tray: could not delete {path}: {err}",
                    "disp-tray: не удалось удалить {path}: {err}",
                    "disp-tray: не вдалося видалити {path}: {err}"
                )
            );
            1
        }
    }
}

/// The autostart file of the Linux desktop.
fn desktop_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=disp tray\n\
         Comment=Tray icon of the AI agent session dispatcher\n\
         Comment[ru]=Значок диспетчера сессий AI-агентов\n\
         Comment[uk]=Значок диспетчера сесій AI-агентів\n\
         Exec={}\n\
         NoDisplay=true\n\
         X-GNOME-Autostart-enabled=true\n",
        exec_quote(&exe.to_string_lossy())
    )
}

/// Why the program at the path `exe` cannot be started from a `.desktop` file.
///
/// The `%` sign starts a field code (`%f`, `%u`). By the specification the sign itself is
/// written `%%`, but GNOME (Gio) does not load such a file at all: it checks that the
/// program from `Exec=` exists without expanding `%%`. And without escaping, Gio cuts `%f`
/// out of the path and starts a program that does not exist. There is no reliable way, so
/// the path is refused.
fn desktop_path_problem(exe: &Path) -> Option<String> {
    exe.to_string_lossy().contains('%').then(|| {
        let exe = exe.display();
        tr!(
            "the path {exe} has a % sign, and the desktop will not start the program from \
             autostart with it; put it in another directory (make install-tray — into ~/.local/bin)",
            "в пути {exe} есть знак %, а с ним рабочий стол программу из автозапуска не \
             запустит; поставь её в другой каталог (make install-tray — в ~/.local/bin)",
            "у шляху {exe} є знак %, а з ним робочий стіл програму з автозапуску не \
             запустить; постав її в інший каталог (make install-tray — у ~/.local/bin)"
        )
    })
}

/// The program path for the `Exec=` line: in quotes, escaped by the Desktop Entry
/// specification, if it has spaces or special characters.
fn exec_quote(path: &str) -> String {
    let plain = |ch: char| ch.is_alphanumeric() || "/._-+".contains(ch);
    if path.chars().all(plain) {
        return path.to_string();
    }
    let mut out = String::from("\"");
    // Inside quotes a character is escaped with a backslash, and in a value of the
    // `.desktop` file the backslash itself is doubled once more. `%` starts a field code
    // (`%f`, `%u`) even inside quotes, so the sign itself is written as `%%`.
    for ch in path.chars() {
        match ch {
            '"' | '`' | '$' => {
                out.push_str("\\\\");
                out.push(ch);
            }
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// The launchd agent: start the icon at login, with the given `PATH`.
fn launch_agent(exe: &Path, path_var: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>local.{NAME}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>{}</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>ProcessType</key>
  <string>Interactive</string>
</dict>
</plist>
"#,
        xml_escape(&exe.to_string_lossy()),
        xml_escape(path_var)
    )
}

/// Escapes text for XML.
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_runs_the_program() {
        let text = desktop_entry(Path::new("/home/u/.local/bin/disp-tray"));
        assert!(text.starts_with("[Desktop Entry]\n"));
        assert!(text.contains("\nExec=/home/u/.local/bin/disp-tray\n"));
    }

    #[test]
    fn exec_paths_with_spaces_are_quoted() {
        assert_eq!(exec_quote("/a b/disp-tray"), "\"/a b/disp-tray\"");
        assert_eq!(exec_quote("/a$b/x"), "\"/a\\\\$b/x\"");
    }

    #[test]
    fn percent_is_not_a_field_code() {
        assert_eq!(exec_quote("/tmp/build%f/disp-tray"), "\"/tmp/build%%f/disp-tray\"");
        assert_eq!(exec_quote("/a%%b"), "\"/a%%%%b\"");
    }

    #[test]
    fn paths_with_percent_are_refused() {
        let problem = desktop_path_problem(Path::new("/tmp/build%f/disp-tray"));
        assert!(problem.is_some_and(|text| text.contains("build%f")));
        assert!(desktop_path_problem(Path::new("/home/u/.local/bin/disp-tray")).is_none());
    }

    #[test]
    fn launch_agent_keeps_path_and_escapes_xml() {
        let text = launch_agent(Path::new("/Users/u/bin/disp-tray"), "/opt/homebrew/bin:/a&b");
        assert!(text.contains("<string>/Users/u/bin/disp-tray</string>"));
        assert!(text.contains("<string>/opt/homebrew/bin:/a&amp;b</string>"));
        assert!(text.contains("<key>RunAtLoad</key>\n  <true/>"));
    }
}
