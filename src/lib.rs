//! disp: a dispatcher of AI agent sessions (Claude Code, Codex CLI, Gemini CLI, Antigravity CLI).
//!
//! The hooks of the agents call `disp hook <agent>`. The program keeps one JSON file per
//! session and shows one table of them: what is working, what waits for a person, what
//! has finished and is not accepted yet. The files and commands are those of the former
//! bash version.
//!
//! State: `${XDG_STATE_HOME:-~/.local/state}/disp/`.
//! Settings: `${XDG_CONFIG_HOME:-~/.config}/disp/env` (lines `KEY=value`).
//!
//! This crate is the core of the dispatcher: the hook, the store, the board and the text
//! panel. The `disp` program and the `disp-gui` graphical shell use it.

pub mod agents;
pub mod antigravity;
pub mod board;
pub mod cli;
pub mod config;
pub mod detect;
pub mod error;
#[cfg(test)]
mod fakeproc;
pub mod handover;
pub mod hook;
pub mod i18n;
pub mod install;
pub mod model;
pub mod notify;
pub mod observe;
pub mod panes;
pub mod procs;
pub mod store;
pub mod text;
pub mod timeline;
pub mod tui;

/// Версия программы в виде `0.8.001`: третья цифра — номер сборки, всегда тремя
/// знаками. Собирается в `build.rs` из версии в `Cargo.toml`; у `disp` и
/// `disp-gui` она общая.
pub const VERSION: &str = env!("DISP_VERSION");
