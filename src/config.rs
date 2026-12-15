//! Paths to the state, settings from the environment and the `env` file, the current time.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The keys read from the settings file. The other lines of the file are ignored: the file
/// is not executed and cannot set an arbitrary variable.
const CONF_KEYS: [&str; 17] = [
    "DISP_TG_TOKEN",
    "DISP_TG_CHAT",
    "DISP_NOTIFY_CMD",
    "DISP_NOTIFY_MIN_SEC",
    "DISP_DESKTOP",
    "DISP_AUTO_OK_ON_EXIT",
    "DISP_STALE_MIN",
    "DISP_DEBUG",
    "DISP_PANE_TITLE",
    "DISP_GFX",
    "DISP_PANE_LABEL",
    "DISP_TERM_EVERYTHING",
    "DISP_GUI_BIN",
    "DISP_TRAY",
    "DISP_TRAY_BIN",
    "DISP_CONTAINERS",
    "DISP_LANG",
];

/// The non-empty value of an environment variable. An empty string counts as absent, as
/// `${VAR:-}` does in shell.
pub fn env_nonempty(key: &str) -> Option<String> {
    env::var_os(key)
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty())
}

/// The current time in unix seconds. `DISP_NOW` replaces it in tests.
pub fn now() -> i64 {
    now_ms().div_euclid(1000)
}

/// The current time in unix milliseconds. `DISP_NOW` replaces it in tests, in seconds,
/// with a fraction where the milliseconds matter (`1010.4`).
pub fn now_ms() -> i64 {
    env_nonempty("DISP_NOW")
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|secs| secs.is_finite())
        .map(|secs| (secs * 1000.0).round() as i64)
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
                .unwrap_or(0)
        })
}

/// Where the dispatcher's files are.
#[derive(Clone, Debug)]
pub struct Paths {
    /// The state directory: `$DISP_STATE_DIR` or `~/.local/state/disp`.
    pub state_dir: PathBuf,
    /// The directory of session files, one JSON file per session.
    pub sessions: PathBuf,
    /// The settings file: `$DISP_CONFIG` or `~/.config/disp/env`.
    pub conf_file: PathBuf,
}

impl Paths {
    /// Finds the paths from the environment variables, as the bash version did.
    pub fn from_env() -> Self {
        let home = PathBuf::from(env_nonempty("HOME").unwrap_or_default());
        let state_dir = env_nonempty("DISP_STATE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                env_nonempty("XDG_STATE_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".local/state"))
                    .join("disp")
            });
        let conf_file = env_nonempty("DISP_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                env_nonempty("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"))
                    .join("disp/env")
            });
        let sessions = state_dir.join("sessions");
        Paths {
            state_dir,
            sessions,
            conf_file,
        }
    }

    /// The journal of status changes.
    pub fn events(&self) -> PathBuf {
        self.state_dir.join("events.jsonl")
    }

    /// The error log of the hook.
    pub fn hook_log(&self) -> PathBuf {
        self.state_dir.join("hook.log")
    }

    /// The lock file, shared with the bash version.
    pub fn lock(&self) -> PathBuf {
        self.state_dir.join("lock")
    }

    /// The lock of the zellij pane at `place` (`zellij:dev#4`), held while a message is
    /// typed into it. Places that differ only in characters unfit for a file name share
    /// one lock.
    pub fn typing_lock(&self, place: &str) -> PathBuf {
        let name: String = place
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        self.state_dir.join(format!("typing.{name}.lock"))
    }

    /// The lock of the running tray icon.
    pub fn tray_lock(&self) -> PathBuf {
        self.state_dir.join("tray.lock")
    }

    /// The error log of the tray icon started through `disp`.
    pub fn tray_log(&self) -> PathBuf {
        self.state_dir.join("tray.log")
    }

    /// Raw hook events; written only with `DISP_DEBUG=1`.
    pub fn payloads(&self) -> PathBuf {
        self.state_dir.join("payloads.tsv")
    }
}

/// Settings: environment variables, and for those not set, values from the file.
/// In the file, as in a shell, the last line of a repeated key wins, and an empty value is
/// the same as no key.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    values: HashMap<&'static str, String>,
}

impl Settings {
    /// Reads the settings. The environment wins over the file; only known keys count in the file.
    pub fn load(conf_file: &Path) -> Self {
        let mut values = fs::read(conf_file)
            .map(|bytes| file_values(&String::from_utf8_lossy(&bytes)))
            .unwrap_or_default();
        // The environment wins over the file.
        for key in CONF_KEYS {
            if let Some(value) = env_nonempty(key) {
                values.insert(key, value);
            }
        }
        Settings { values }
    }

    /// The value of a setting, if it is set and not empty.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    /// An integer setting; `default` when it is missing or not a number.
    pub fn int(&self, key: &str, default: i64) -> i64 {
        self.get(key)
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(default)
    }
}

/// Parses a `KEY=value` line. Comments and empty lines give `None`.
fn parse_line(line: &str) -> Option<(String, String)> {
    let (name, value) = line.split_once('=').unwrap_or((line, ""));
    let name = name.trim();
    if name.is_empty() || name.starts_with('#') {
        return None;
    }
    let name = name.strip_prefix("export ").unwrap_or(name).trim();
    let value = value.strip_suffix('\r').unwrap_or(value);
    let value = strip_pair(strip_pair(value, '"'), '\'');
    Some((name.to_string(), value.to_string()))
}

/// Strips one `quote` from each end, if it is there.
fn strip_pair(text: &str, quote: char) -> &str {
    let text = text.strip_prefix(quote).unwrap_or(text);
    text.strip_suffix(quote).unwrap_or(text)
}

/// The known keys from the text of the settings file. As in a shell: the last line of a
/// repeated key wins, and an empty value is the same as no key.
fn file_values(text: &str) -> HashMap<&'static str, String> {
    let mut values = HashMap::new();
    for line in text.lines() {
        let Some((name, value)) = parse_line(line) else {
            continue;
        };
        if let Some(key) = CONF_KEYS.iter().copied().find(|known| *known == name) {
            values.insert(key, value);
        }
    }
    values.retain(|_, value: &mut String| !value.is_empty());
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_lines_are_data_not_shell() {
        assert_eq!(parse_line("# комментарий"), None);
        assert_eq!(parse_line(""), None);
        assert_eq!(
            parse_line("DISP_STALE_MIN=\"1\""),
            Some(("DISP_STALE_MIN".to_string(), "1".to_string()))
        );
        assert_eq!(
            parse_line("export DISP_TG_CHAT='-100=x'\r"),
            Some(("DISP_TG_CHAT".to_string(), "-100=x".to_string()))
        );
        let (name, value) = parse_line("EVIL=$(touch /tmp/pwned)").unwrap_or_default();
        assert_eq!(name, "EVIL");
        assert_eq!(value, "$(touch /tmp/pwned)");
    }

    #[test]
    fn the_last_line_of_a_repeated_key_wins() {
        let text = "DISP_LANG=uk\nDISP_LANG=\nDISP_LANG=en\nDISP_STALE_MIN=5\nUNKNOWN=1\n";
        let values = file_values(text);
        assert_eq!(values.get("DISP_LANG").map(String::as_str), Some("en"));
        assert_eq!(values.get("DISP_STALE_MIN").map(String::as_str), Some("5"));
        assert_eq!(values.len(), 2);
        // The last assignment is empty: there is no key, as in a shell.
        assert!(!file_values("DISP_LANG=uk\nDISP_LANG=\n").contains_key("DISP_LANG"));
    }
}
