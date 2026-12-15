//! The live panel of `disp watch`: the list of sessions with a selected row and keys.
//!
//! The panel only reads session files and writes to them the same as the commands `disp ok`
//! and `disp name`. Sessions are read again when the directory of their files changes,
//! and once a second, so that the ages keep counting.

mod app;
mod gfx;
mod view;

use std::io::{self, IsTerminal, Write};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use chrono::Local;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};

use self::app::{App, Command, Mode};
use self::gfx::{CellSize, Gfx};
use crate::agents;
use crate::board::{self, Accepted, Board, Row};
use crate::cli;
use crate::config::{self, Paths, Settings};
use crate::error::Result;
use crate::panes;
use crate::observe;
use crate::store::{self, Held, Signature, Store};
use crate::text::warn;
use crate::timeline::History;
use crate::{t, tr};

/// How often the panel checks keys and session files.
const POLL: Duration = Duration::from_millis(200);
/// How long to wait for the panel to exit by itself on a signal or after the terminal is gone,
/// before ending the process.
const EXIT_GRACE: Duration = Duration::from_secs(1);
/// How often to check that the terminal is still there.
const TERMINAL_CHECK: Duration = Duration::from_secs(2);
/// How many of the last journal entries the panel shows.
const JOURNAL_LINES: usize = 500;
/// How many of the last journal entries go into the timelines.
const HISTORY_LINES: usize = 20_000;

/// `disp watch [--plain] [sec]`: the live panel. Without a terminal or with `--plain`, a plain
/// table that is redrawn every `sec` seconds.
pub fn watch(args: &[String]) -> u8 {
    let plain = args.iter().any(|arg| arg == "--plain");
    if plain || !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        let seconds = args
            .iter()
            .find_map(|arg| arg.parse::<f64>().ok())
            .filter(|value| *value > 0.0);
        return cli::watch_plain(Duration::from_secs_f64(seconds.unwrap_or(2.0)));
    }
    cli::tray_alongside(&Board::load());
    match run() {
        Ok(()) => 0,
        Err(err) => {
            warn(&format!("disp watch: {err}"));
            1
        }
    }
}

/// Takes over the terminal, runs the panel loop and returns the terminal to its former state.
fn run() -> Result<()> {
    // SIGTERM and SIGHUP: exit through the common path, so that the terminal is restored.
    // But if the terminal is gone, the main thread may get stuck reading keys: at the end of
    // the stream and on EIO crossterm reads in a loop and never gets back to checking the flag,
    // taking a whole core. So after a second the process ends by itself.
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let _ = ctrlc::set_handler(move || stop_then_exit(&flag));
    watch_terminal(Arc::clone(&stop));

    // The terminal must be asked about image support before reading keys starts.
    enable_raw_mode()?;
    let mut gfx = graphics(&Settings::load(&Paths::from_env().conf_file));
    let mut terminal = match ratatui::try_init() {
        Ok(terminal) => terminal,
        Err(err) => {
            let _ = disable_raw_mode();
            return Err(err.into());
        }
    };
    let outcome = event_loop(&mut terminal, &stop, &mut gfx);
    if let Some(gfx) = gfx.as_mut() {
        let _ = send(&gfx.clear());
    }
    ratatui::restore();
    outcome
}

/// Asks the panel loop to stop, and ends the process if the loop has not managed it within
/// `EXIT_GRACE`. Leaving `run` ends the process sooner, and `process::exit` is never reached.
fn stop_then_exit(stop: &AtomicBool) {
    stop.store(true, Ordering::Relaxed);
    thread::sleep(EXIT_GRACE);
    process::exit(1);
}

/// Terminal watchdog: when the terminal was closed but the signal did not reach the panel (it
/// is not in the foreground of its terminal), the panel ends anyway. For a terminal that is
/// gone `isatty` is false: the kernel answers requests to it with an EIO error.
fn watch_terminal(stop: Arc<AtomicBool>) {
    let spawned = thread::Builder::new()
        .name("disp-tty".to_string())
        .spawn(move || {
            loop {
                thread::sleep(TERMINAL_CHECK);
                if !io::stdin().is_terminal() {
                    stop_then_exit(&stop);
                }
            }
        });
    if let Err(err) = spawned {
        warn(&tr!(
            "disp watch: terminal watchdog not started: {err}",
            "disp watch: сторож терминала не запущен: {err}",
            "disp watch: сторож термінала не запущено: {err}"
        ));
    }
}

/// Decides whether to draw the timelines as images. `DISP_GFX=0` turns images off, `DISP_GFX=1`
/// turns them on without asking the terminal; otherwise the terminal is asked whether it knows
/// the protocol. Without the cell size in pixels images are impossible in any case.
fn graphics(settings: &Settings) -> Option<Gfx> {
    let wanted = match settings.get("DISP_GFX") {
        Some("0") => false,
        Some("1") => true,
        _ => gfx::probe(),
    };
    if !wanted {
        return None;
    }
    CellSize::detect().map(Gfx::new)
}

/// Writes commands straight to the terminal, past the panel's drawing.
fn send(commands: &str) -> io::Result<()> {
    if commands.is_empty() {
        return Ok(());
    }
    let mut out = io::stdout().lock();
    out.write_all(commands.as_bytes())?;
    out.flush()
}

/// The panel loop: read the sessions again if they changed, draw, handle a key.
fn event_loop(
    terminal: &mut DefaultTerminal,
    stop: &AtomicBool,
    gfx: &mut Option<Gfx>,
) -> Result<()> {
    let paths = Paths::from_env();
    // Records of earlier versions: the task may have been named after a temporary directory
    // of the agent.
    board::repair_roots(&Board::load());
    let mut app = App::default();
    let mut seen: Option<(Signature, i64)> = None;
    let mut history_seen: Option<Option<(SystemTime, u64)>> = None;
    let mut reload = true;
    let mut redraw = true;
    // Agents in containers: a background thread writes their changes to the session files,
    // and the panel sees them like hook events, without waiting for `docker exec`.
    observe::watch(Store::new(paths.clone()));
    while !stop.load(Ordering::Relaxed) {
        let stamp = (store::dir_signature(&paths.sessions), config::now());
        if reload || seen.as_ref() != Some(&stamp) {
            let board = Board::load();
            app.set_rows(board.visible(app.show_all), board.now);
            seen = Some(stamp);
            reload = false;
            redraw = true;
            // The journal for the timelines is read again only when it has changed.
            let journal = store::file_stamp(&paths.events());
            if app.timeline && history_seen != Some(journal) {
                app.history = History::from_events(&board::journal(&paths, HISTORY_LINES));
                history_seen = Some(journal);
            }
        }
        if redraw {
            let local = Local::now();
            app.utc_offset = i64::from(local.offset().local_minus_utc());
            app.cell_px = gfx.as_ref().map(|gfx| gfx.cell.width);
            let clock = local.format("%H:%M:%S").to_string();
            terminal.draw(|frame| view::draw(frame, &mut app, &clock))?;
            if let Some(gfx) = gfx.as_mut() {
                send(&gfx.sync(&app.lanes))?;
            }
            redraw = false;
        }
        if !event::poll(POLL)? {
            continue;
        }
        match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                redraw = true;
                match app.on_key(key) {
                    Some(Command::Quit) => break,
                    Some(command) => {
                        execute(command, &mut app, &paths);
                        reload = true;
                    }
                    None => {}
                }
            }
            Event::Resize(..) => {
                // On a resize the panel clears the screen, and the images go with it.
                if let Some(gfx) = gfx.as_mut() {
                    send(&gfx.reset())?;
                }
                redraw = true;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Runs an action on the selected row and reports the result in the bottom line.
fn execute(command: Command, app: &mut App, paths: &Paths) {
    match command {
        Command::Quit | Command::Reload => {}
        Command::Journal => {
            app.journal = board::journal(paths, JOURNAL_LINES);
            app.mode = Mode::Journal { scroll: 0 };
        }
        Command::Focus => {
            let outcome = app.selected_row().map(|row| panes::focus(&row.session));
            match outcome {
                Some(Ok(text)) => app.notify(text, false),
                Some(Err(text)) => app.notify(text, true),
                None => {}
            }
        }
        Command::Approve => {
            // The question the row showed: Enter must answer that one, not another that
            // a sweep elsewhere found meanwhile. `panes::approve` reads the record again
            // under the lock.
            let Some(row) = app.selected_row() else {
                return;
            };
            let (path, shown) = (row.path.clone(), row.session.shown_question());
            match panes::approve(&path, &shown) {
                Ok(text) => app.notify(text, false),
                Err(text) => app.notify(text, true),
            }
        }
        Command::Accept { force } => {
            let Some((board, _lock, mut row)) = fresh(app) else {
                return;
            };
            match board::accept(&mut row, board.now, force) {
                Ok(Accepted::Yes) => {
                    let summary = row.summary();
                    app.notify(tr!("removed: {summary}", "убрано: {summary}", "прибрано: {summary}"), false);
                }
                // While we were looking at the screen, the session started working again: ask.
                Ok(Accepted::StillActive) => app.mode = Mode::Confirm,
                Err(err) => app.notify(not_saved(&err), true),
            }
        }
        Command::Unaccept => {
            let Some((_board, _lock, mut row)) = fresh(app) else {
                return;
            };
            match board::unaccept(&mut row) {
                Ok(()) => {
                    let summary = row.summary();
                    app.notify(
                        tr!(
                            "back in the list: {summary}",
                            "возвращено в список: {summary}",
                            "повернуто до списку: {summary}"
                        ),
                        false,
                    );
                }
                Err(err) => app.notify(not_saved(&err), true),
            }
        }
        Command::Rename(title) => {
            let Some((board, _lock, mut row)) = fresh(app) else {
                return;
            };
            match board::rename(&mut row, &title) {
                Ok(()) => {
                    if panes::enabled(&board.settings)
                        && !row.session.ended
                        && !agents::exited(&row.session)
                    {
                        panes::apply(&row.session, true);
                    }
                    app.notify(tr!("named: {title}", "названо: {title}", "названо: {title}"), false);
                }
                Err(err) => app.notify(not_saved(&err), true),
            }
        }
    }
}

/// The selected row, read again from disk under the store lock. The lock is held while the
/// second element of the result is alive.
fn fresh(app: &mut App) -> Option<(Board, Held, Row)> {
    let path = app.selected_row()?.path.clone();
    let board = Board::load();
    match board.fresh(&path) {
        Ok(Some((lock, row))) => Some((board, lock, row)),
        Err(err) => {
            app.notify(not_saved(&err), true);
            None
        }
        Ok(None) => {
            app.notify(
                t!(
                    "this session is no longer in the list",
                    "этой сессии уже нет в списке",
                    "цієї сесії вже немає в списку"
                ),
                true,
            );
            None
        }
    }
}

/// "Not saved: …" in the interface language.
fn not_saved(err: &dyn std::fmt::Display) -> String {
    tr!("not saved: {err}", "не записано: {err}", "не записано: {err}")
}
