//! The postman: carries the letters of the agent protocol between AI agents, so that a
//! person does not have to.
//!
//! An agent that has finished its turn leaves a letter in a task folder of its project: it
//! asks for a review, reviews, or answers a review. The postman posts the letter to the pull
//! request, wakes the author of the pull request to answer a review or to merge, and brings
//! everything else to the owner. It never merges, pushes or answers a permission request,
//! and what it tells an agent is a sentence of its own with the path of the letter.

mod carrier;
mod config;
mod container;
mod ledger;
mod letter;
mod outside;
mod project;
mod repository;
mod state;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use disp::config::{Paths, Settings};
use disp::text::{age, emit, warn};
use disp::{VERSION, tr};

use crate::carrier::Carrier;
use crate::config::Config;
use crate::outside::Outside;
use crate::state::State;

/// How often the running postman looks through the mailboxes.
const EVERY: Duration = Duration::from_secs(3);

fn main() -> ExitCode {
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["run", flags @ ..] => run(flags),
        ["status"] => status(),
        ["pause"] => pause(true),
        ["resume"] => pause(false),
        ["send", letter] => send(letter, None),
        ["send", letter, session] => send(letter, Some(session)),
        ["drop", letter] => drop_letter(letter),
        ["-V" | "--version" | "version"] => {
            emit(&format!("postman {VERSION}\n"));
            Ok(())
        }
        ["-h" | "--help" | "help"] => {
            emit(&usage());
            Ok(())
        }
        _ => {
            warn(usage().trim_end());
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            warn(&format!("postman: {err}"));
            ExitCode::FAILURE
        }
    }
}

/// `postman run [--dry-run] [--once]`: carries letters until it is stopped.
fn run(flags: &[&str]) -> Result<(), String> {
    let (mut dry, mut once) = (false, false);
    for flag in flags {
        match *flag {
            "--dry-run" => dry = true,
            "--once" => once = true,
            other => {
                return Err(tr!(
                    "unknown option {other}",
                    "неизвестный ключ {other}",
                    "невідомий ключ {other}"
                ));
            }
        }
    }
    let state = open(dry)?;
    // `postman status` takes the lock for a moment to see whether it is free.
    let Some(_running) = state.run_lock(Duration::from_secs(1))? else {
        return Err(tr!("already running", "уже работает", "вже працює"));
    };
    let mut carrier = carrier(&state)?;
    let stop = Arc::new(AtomicBool::new(false));
    let asked = Arc::clone(&stop);
    ctrlc::set_handler(move || asked.store(true, Ordering::Relaxed))
        .map_err(|err| err.to_string())?;
    let mut trouble = String::new();
    while !stop.load(Ordering::Relaxed) {
        let looked = carrier.look();
        if once {
            return looked;
        }
        // The same trouble at every look is told once.
        let told = looked.err().unwrap_or_default();
        if told != trouble && !told.is_empty() {
            warn(&format!("postman: {told}"));
        }
        trouble = told;
        let until = Instant::now() + EVERY;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

/// `postman status`: whether it runs, what is wrong, and which letters wait for what.
fn status() -> Result<(), String> {
    let mut told = String::new();
    let mut wrong = Ok(());
    for dry in [false, true] {
        let state = open(dry)?;
        let runs = state.run_lock(Duration::ZERO)?.is_none();
        if dry && !runs {
            continue;
        }
        let name = if dry {
            "postman run --dry-run"
        } else {
            "postman"
        };
        told.push_str(&match (runs, state.paused()) {
            (true, false) => tr!("{name}: running", "{name}: работает", "{name}: працює"),
            (true, true) => tr!(
                "{name}: running, paused",
                "{name}: работает, на паузе",
                "{name}: працює, на паузі"
            ),
            (false, false) => tr!(
                "{name}: not running",
                "{name}: не запущен",
                "{name}: не запущено"
            ),
            (false, true) => tr!(
                "{name}: not running, paused",
                "{name}: не запущен, на паузе",
                "{name}: не запущено, на паузі"
            ),
        });
        told.push('\n');
        for trouble in state.troubles() {
            let since = age(disp::config::now() - trouble.since);
            told.push_str(&format!("  {since}  {}\n", trouble.what));
        }
        let queue = state.queue().unwrap_or_else(|err| {
            wrong = Err(err.to_string());
            Vec::new()
        });
        for item in queue {
            let waited = age(disp::config::now() - item.since);
            told.push_str(&format!(
                "  {} PR #{} {} r{}  {waited}  {}\n    {}\n",
                item.project,
                item.pr,
                item.kind,
                item.round,
                item.why,
                item.letter.display()
            ));
        }
    }
    emit(&told);
    wrong
}

/// `postman pause` and `postman resume`.
fn pause(on: bool) -> Result<(), String> {
    open(false)?.pause(on).map_err(|err| err.to_string())
}

/// `postman send <letter> [session]`: delivers the letter now.
fn send(letter: &str, session: Option<&str>) -> Result<(), String> {
    carrier(&open(false)?)?.send(&absolute(letter)?, session)
}

/// `postman drop <letter>`: the letter is left alone from now on.
fn drop_letter(letter: &str) -> Result<(), String> {
    carrier(&open(false)?)?.drop(&absolute(letter)?)
}

/// The state of the postman, next to that of disp.
fn open(dry: bool) -> Result<State, String> {
    State::open(&Paths::from_env().state_dir, dry).map_err(|err| err.to_string())
}

/// A postman with the settings from `postman.toml` next to the settings file of disp.
fn carrier(state: &State) -> Result<Carrier, String> {
    let conf_file = Paths::from_env().conf_file;
    let config = Config::load(&conf_file.with_file_name("postman.toml"))?;
    let outside = Outside {
        dry: state.dry,
        settings: Settings::load(&conf_file),
    };
    Ok(Carrier::new(config, state.clone(), outside))
}

/// The path of a letter as the mailboxes have it.
fn absolute(letter: &str) -> Result<PathBuf, String> {
    PathBuf::from(letter)
        .canonicalize()
        .map_err(|err| format!("{letter}: {err}"))
}

/// The help.
fn usage() -> String {
    tr!(
        "postman {VERSION} — carries the letters of the agent protocol between AI agents

  postman run            carry letters until stopped; those written before the first start
                         are left alone
      --dry-run          only tell what it would do, do nothing
      --once             look through the mailboxes once and end
  postman status         whether it runs, and which letters wait for what
  postman pause          stop doing anything; what waits stays in the queue
  postman resume         go on
  postman send <letter> [session]
                         deliver a letter now, also while paused or after the last round;
                         a pane in focus or a busy agent still gets nothing
  postman drop <letter>  leave a letter alone from now on

Settings: postman.toml next to the settings file of disp.
",
        "postman {VERSION} — носит письма протокола агентов между AI-агентами

  postman run            носить письма, пока не остановят; написанные до первого запуска
                         не трогает
      --dry-run          только показывать, что сделал бы, ничего не делать
      --once             просмотреть почту один раз и закончить
  postman status         работает ли он и какие письма чего ждут
  postman pause          ничего не делать; что ждёт, остаётся в очереди
  postman resume         продолжить
  postman send <письмо> [сессия]
                         доставить письмо сейчас, в том числе на паузе и после последнего
                         раунда; в панель в фокусе и занятому агенту всё равно не печатает
  postman drop <письмо>  больше не трогать это письмо

Настройки: postman.toml рядом с файлом настроек disp.
",
        "postman {VERSION} — носить листи протоколу агентів між AI-агентами

  postman run            носити листи, доки не зупинять; написаних до першого запуску
                         не чіпає
      --dry-run          лише показувати, що зробив би, нічого не робити
      --once             переглянути пошту один раз і закінчити
  postman status         чи працює він і які листи чого чекають
  postman pause          нічого не робити; що чекає, лишається в черзі
  postman resume         продовжити
  postman send <лист> [сесія]
                         доставити лист зараз, зокрема на паузі та після останнього
                         раунду; у панель у фокусі й зайнятому агенту однаково не друкує
  postman drop <лист>    більше не чіпати цей лист

Налаштування: postman.toml поруч із файлом налаштувань disp.
"
    )
}
