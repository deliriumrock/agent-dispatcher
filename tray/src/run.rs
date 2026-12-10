//! The life of the icon: shows it, looks at the sessions directory once a second, updates
//! the icon and the menu, and handles clicks.
//!
//! Each system has its own event loop. On Linux a D-Bus thread (`ksni`) serves the icon,
//! and the main thread only has to wait for signals from a channel. On macOS the menu lives
//! only with the AppKit event loop on the main thread; `tao` runs it.

use std::sync::Arc;
use std::time::Duration;

use disp::board::Board;
use disp::config;
use disp::notify;
use disp::observe;
use disp::store::{self, Signature, Store};
use disp::tr;
use tray_icon::menu::MenuEvent;
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::actions;
use crate::icon;
use crate::menu;
use crate::model::{Action, Tray};
use crate::startup::Outcome;

/// How often to check whether the sessions directory has changed.
const POLL: Duration = Duration::from_secs(1);
/// How often to recompute the icon even if the files did not change: a session becomes
/// quiet over time, and the process check sees processes change.
const RECHECK_SEC: i64 = 30;

/// A signal from the tray to the main thread.
#[derive(Clone, Debug)]
pub enum Signal {
    /// The menu item with this id was clicked.
    Menu(String),
    /// The icon was activated: a double click in GNOME, a click in KDE.
    Activate,
}

/// Whether to go on after a signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// Keep running.
    Go,
    /// Remove the icon and exit.
    Quit,
}

/// The icon and what it shows now.
pub struct App {
    store: Store,
    tray: Tray,
    seen: Option<(Signature, i64)>,
    icon: Option<TrayIcon>,
}

impl App {
    /// The icon from the dispatcher files; it appears on screen after `show`.
    pub fn new(store: Store) -> Self {
        // Agents in containers: a background thread writes their changes to the session
        // files, and the icon sees them like hook events, without waiting for `docker exec`.
        observe::watch(store.clone());
        App {
            store,
            tray: Tray::default(),
            seen: None,
            icon: None,
        }
    }

    /// Shows the icon. On macOS it is called only from the running event loop.
    pub fn show(&mut self) -> Result<(), String> {
        let tray = self.read();
        let builder = TrayIconBuilder::new().with_id("disp");
        // On Linux the title is the name of the icon for the shell and the tooltip. On macOS
        // it would become a label next to the icon in the menu bar.
        let builder = if cfg!(target_os = "macos") {
            builder
        } else {
            builder.with_title("disp")
        };
        let icon = builder
            .with_icon(picture(&tray)?)
            .with_tooltip(&tray.summary)
            .with_menu(Box::new(menu::build(&tray)?))
            .build()
            .map_err(|err| tr!("icon not created: {err}", "значок не создан: {err}", "значок не створено: {err}"))?;
        self.icon = Some(icon);
        self.tray = tray;
        Ok(())
    }

    /// Rereads the sessions if their directory changed or it is time, and updates the
    /// icon if what it shows has changed.
    pub fn refresh(&mut self) {
        if self.seen.as_ref() == Some(&self.stamp()) {
            return;
        }
        let next = self.read();
        if next == self.tray {
            return;
        }
        if let Some(icon) = self.icon.as_mut() {
            if (next.level, next.count) != (self.tray.level, self.tray.count) {
                match picture(&next) {
                    Ok(picture) => {
                        if let Err(err) = icon.set_icon(Some(picture)) {
                            warn(&tr!(
                                "icon not updated: {err}",
                                "значок не обновлён: {err}",
                                "значок не оновлено: {err}"
                            ));
                        }
                    }
                    Err(err) => warn(&err),
                }
            }
            if let Err(err) = icon.set_tooltip(Some(&next.summary)) {
                warn(&tr!(
                    "tooltip not updated: {err}",
                    "подсказка не обновлена: {err}",
                    "підказку не оновлено: {err}"
                ));
            }
            match menu::build(&next) {
                Ok(menu) => icon.set_menu(Some(Box::new(menu))),
                Err(err) => warn(&err),
            }
        }
        self.tray = next;
    }

    /// Handles a click. A failure is shown as a notification: there is no window to write it in.
    pub fn handle(&mut self, signal: Signal) -> Flow {
        let action = match signal {
            Signal::Menu(id) => Action::parse(&id),
            Signal::Activate => Some(Action::Open),
        };
        let Some(action) = action else {
            return Flow::Go;
        };
        let (outcome, about) = match (&action, action.key()) {
            (Action::Quit, _) => return Flow::Quit,
            (Action::Open, _) => (actions::open_panel(), String::new()),
            (_, Some(key)) => match self.tray.entry(key) {
                Some(entry) => (actions::on_session(&action, &entry.path), entry.text.clone()),
                None => (Err(actions::gone()), String::new()),
            },
            (_, None) => return Flow::Go,
        };
        if let Err(text) = outcome {
            warn(&text);
            notify::desktop(&format!("disp: {text}"), &about);
        }
        self.seen = None;
        self.refresh();
        Flow::Go
    }

    /// A fresh model of the icon from the files.
    fn read(&mut self) -> Tray {
        self.seen = Some(self.stamp());
        let board = Board::load();
        Tray::from_rows(&board.visible(false), board.now)
    }

    /// A fingerprint of what the icon depends on: the session files and the time in steps
    /// of `RECHECK_SEC`.
    fn stamp(&self) -> (Signature, i64) {
        (
            store::dir_signature(&self.store.paths.sessions),
            config::now().div_euclid(RECHECK_SEC),
        )
    }
}

/// The icon picture for the model.
fn picture(tray: &Tray) -> Result<Icon, String> {
    Icon::from_rgba(icon::render(tray.level, tray.count), icon::SIZE, icon::SIZE)
        .map_err(|err| {
            tr!(
                "the icon picture does not fit: {err}",
                "картинка значка не годится: {err}",
                "зображення значка не годиться: {err}"
            )
        })
}

/// A message to the program's error log.
fn warn(text: &str) {
    eprintln!("disp-tray: {text}");
}

/// Passes the tray signals to `sink`. `activate`: whether to pass clicks on the icon; on
/// macOS a click opens the menu and has no action of its own.
fn listen(sink: impl Fn(Signal) + Send + Sync + 'static, activate: bool) {
    let sink = Arc::new(sink);
    let menu_sink = Arc::clone(&sink);
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        menu_sink(Signal::Menu(event.id.0));
    }));
    if activate {
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                sink(Signal::Activate);
            }
        }));
    }
}

/// Shows the icon, passes the result to `told` (shown, or why not) and on success keeps
/// the icon going.
fn begin(app: &mut App, told: impl FnOnce(&Outcome)) -> Result<(), ()> {
    match app.show() {
        Ok(()) => {
            told(&Outcome::Shown);
            Ok(())
        }
        Err(err) => {
            warn(&err);
            told(&Outcome::Failed(err));
            Err(())
        }
    }
}

/// Shows the icon and runs it until "Remove the icon" is clicked. Passes the result of
/// showing it to `told`. Returns the exit code of the program.
#[cfg(not(target_os = "macos"))]
pub fn run(mut app: App, told: impl FnOnce(&Outcome)) -> u8 {
    use std::sync::mpsc::{self, RecvTimeoutError};

    let (sender, signals) = mpsc::channel();
    listen(
        move |signal| {
            let _ = sender.send(signal);
        },
        true,
    );
    if begin(&mut app, told).is_err() {
        return 1;
    }
    loop {
        match signals.recv_timeout(POLL) {
            Ok(signal) => {
                if app.handle(signal) == Flow::Quit {
                    return 0;
                }
            }
            Err(RecvTimeoutError::Timeout) => app.refresh(),
            Err(RecvTimeoutError::Disconnected) => return 1,
        }
    }
}

/// Shows the icon and runs it until "Remove the icon" is clicked. Passes the result of
/// showing it to `told`. The AppKit event loop does not return: the program exits from it.
#[cfg(target_os = "macos")]
pub fn run(mut app: App, told: impl FnOnce(&Outcome) + 'static) -> u8 {
    use std::sync::Mutex;
    use std::time::Instant;

    use tao::event::{Event, StartCause};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};

    let mut event_loop = EventLoopBuilder::<Signal>::with_user_event().build();
    // Only the icon in the menu bar: no icon in the Dock and no menu of the program's own.
    event_loop.set_activation_policy(ActivationPolicy::Accessory);
    let proxy = Mutex::new(event_loop.create_proxy());
    listen(
        move |signal| {
            if let Ok(proxy) = proxy.lock() {
                let _ = proxy.send_event(signal);
            }
        },
        false,
    );
    let mut told = Some(told);
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + POLL);
        match event {
            // The menu bar icon is created when the event loop is already running.
            Event::NewEvents(StartCause::Init) => {
                if let Some(told) = told.take()
                    && begin(&mut app, told).is_err()
                {
                    *control_flow = ControlFlow::ExitWithCode(1);
                }
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => app.refresh(),
            Event::UserEvent(signal) => {
                if app.handle(signal) == Flow::Quit {
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    })
}
