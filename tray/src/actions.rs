//! What the menu buttons do. Each one rereads the session file under the store lock:
//! between building the menu and the click, a hook may have changed the session.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use disp::board::{self, Accepted, Board, Row};
use disp::{cli, panes, tr};

use crate::model::Action;

/// Runs the action on the session from the file `path`. `Ok`: what was done; `Err`: why
/// it cannot be done; both strings are for a human.
pub fn on_session(action: &Action, path: &Path) -> Result<String, String> {
    // Enter goes to the agent's pane: `panes::approve` reads the record again itself,
    // under the lock, as `disp yes` does.
    if let Action::Approve { question, .. } = action {
        return panes::approve(path, question);
    }
    let board = Board::load();
    let (lock, mut row) = board
        .fresh(path)
        .map_err(|err| not_saved(&err))?
        .ok_or_else(gone)?;
    match action {
        Action::Focus(_) => {
            drop(lock);
            panes::focus(&row.session)
        }
        Action::Remove(_) => remove(&board, &mut row),
        Action::Approve { .. } | Action::Open | Action::Quit => Ok(String::new()),
    }
}

/// Removes the session from the list. It does not remove a working one: that is decided
/// in the panel, where you can see what is going on with it.
fn remove(board: &Board, row: &mut Row) -> Result<String, String> {
    match board::accept(row, board.now, false) {
        Ok(Accepted::Yes) => {
            let summary = row.summary();
            Ok(tr!("removed: {summary}", "убрано: {summary}", "прибрано: {summary}"))
        }
        Ok(Accepted::StillActive) => {
            Err(tr!(
            "the session is working again — it can be removed in the panel (disp watch)",
            "сессия снова работает — убрать её можно в панели (disp watch)",
            "сесія знову працює — прибрати її можна в панелі (disp watch)"
        ))
        }
        Err(err) => Err(not_saved(&err)),
    }
}

/// Opens the graphical shell as a separate window, independent of the icon.
pub fn open_panel() -> Result<String, String> {
    let board = Board::load();
    let Some(program) = cli::gui_program(&board) else {
        return Err(tr!(
            "disp-gui not found (build and install: make install-gui)",
            "не найдена программа disp-gui (собрать и поставить: make install-gui)",
            "не знайдено програму disp-gui (зібрати й поставити: make install-gui)"
        ));
    };
    let mut child = Command::new(&program)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|err| {
            let program = program.display();
            tr!(
                "could not start {program}: {err}",
                "не удалось запустить {program}: {err}",
                "не вдалося запустити {program}: {err}"
            )
        })?;
    // The icon lives long: a closed window has to be reaped, or a zombie process is left.
    std::thread::spawn(move || child.wait());
    Ok(tr!("panel opened", "открыта панель", "панель відкрито"))
}

/// "Not saved: …" in the interface language.
fn not_saved(err: &dyn std::fmt::Display) -> String {
    tr!("not saved: {err}", "не записано: {err}", "не записано: {err}")
}

/// "This session is no longer in the list" in the interface language.
pub fn gone() -> String {
    tr!(
        "this session is no longer in the list",
        "этой сессии уже нет в списке",
        "цієї сесії вже немає в списку"
    )
}
