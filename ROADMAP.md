# disp roadmap

> Translated on 2026-12-10 from the Russian original, which is kept unchanged in
> [ROADMAP.ru.md](ROADMAP.ru.md) for reference and is not updated. Maintain this file.

Where to take the dispatcher next: a service, buttons in Telegram, apps for iOS
and Android. State as of 2026-11-16, build 0.8.009.

## What there is now

- The Claude Code, Codex and Gemini hooks write one file per session to
  `~/.local/state/disp/`. All readers work with these files directly, on the
  same machine.
- `disp watch` is the main panel in the terminal: the list, the timeline, zellij
  pane labels, the actions "accept" (`a`), "remove" (`x`), "go to" (`g`).
- `disp yes <id>` answers the agent "yes" from the command line: Enter in its
  zellij pane.
- Notifications: the desktop (`notify-send` on Linux, `osascript` on macOS) and
  Telegram, one way only, with no buttons.
- `disp gui`: a Slint graphical shell (the `gui/` package), in a terminal pane
  through term-everything or as a separate window.
- `disp tray`: a tray icon on Linux and macOS (the `tray/` package), since
  0.8.006; since 0.8.007 `disp watch` and `disp gui` show it themselves.

## The main limitation

The tray lives on the same machine and can read the files, as `disp watch`
does. A phone has no access to the files: it needs a service that serves the
state and takes actions, and a path to that service over the network. So the
mobile apps start not with an app but with a service.

The "accept" action from a phone is remote control of an agent that runs
commands on your machine. Its requirements are not up for discussion:

- the service listens only on a local address or a private network (Tailscale),
  not on the internet;
- every request needs a token;
- before "yes" you see what exactly you agree to: the tool and the command;
- every action is written to the `events.jsonl` log with a mark of where it
  came from.

## Stages

### 1. Tray icon (Linux and macOS) — done in 0.8.006

You see who is waiting even when the terminal is minimized.

- The icon is a tile with rounded corners and the session count, coloured by
  the precedence of the table: waiting for you (yellow), working (blue), only
  done ones are left (green), only idle ones (grey); no open sessions — an
  empty grey frame.
- The menu: the groups "Waiting for you", "Working", "Idle", "Done", in the
  order of the table; each session has a submenu with its status, its place
  and the buttons "Answer "yes"", "Go to the pane", "Remove from the list"; at
  the bottom, "Open the panel" (`disp-gui` as a window) and "Remove the icon".
  In GNOME a double click on the icon opens the panel.
- Technically: the `tray-icon` crate. On Linux, the `ksni` backend, the
  StatusNotifierItem protocol over D-Bus, no GTK; on macOS, the AppKit menu bar,
  with the event loop run by `tao`. The data: the same files and the same `disp`
  library.
- Tested on Ubuntu 26.04 (GNOME 50, the AppIndicator extension): the menu and
  clicks over D-Bus, colour changes, answering "yes" in a zellij pane. On macOS
  the code only builds (`cargo check --target aarch64-apple-darwin`); a run on
  a real Mac is still ahead.

Left to do:

- "Go to the pane" moves the zellij focus but does not raise the terminal
  window: on Wayland other programs are not allowed to do that. On macOS the
  window can be raised with `open -a <terminal>`, which needs a setting with
  the terminal name.
- Buttons right in desktop notifications: `notify-send` supports actions
  (`--action`), and "Yes" can be pressed without opening anything.

### 2. The `disp serve` service

The base for everything remote.

- One long-running process: it watches the sessions directory and serves the
  state (`GET /sessions`, a stream of changes over SSE), and takes actions
  (`POST /sessions/<id>/yes`, `/ok`, `/name`).
- Inside, the same library as in `disp watch`: the rules, the sorting, the
  "the agent is still waiting" check before pressing Enter.
- Runs as a systemd user service.
- The token is in `~/.config/disp/env`, like the Telegram token.

### 3. Buttons in Telegram

The fastest way to the phone: it works on iOS and Android at once, with no app
stores.

- The "✋ waiting for you" notification gets the buttons "Yes", "Remove",
  "Details".
- `disp serve` takes the bot's answers (polling `getUpdates`, with no external
  address).
- Only presses from the configured chat `DISP_TG_CHAT` are accepted.

Limitation: the notification text now leaves out prompts and code on purpose.
To decide on "yes" knowingly, you need to see the command, which means it goes
to Telegram. That decision is yours.

### 4. A phone app: a web app (PWA) first

One app on iOS and Android, with no app stores and no Apple developer account.

- `disp serve` also serves a page: the list, the timelines, the buttons. On the
  phone it is added to the home screen as an app.
- Push notifications: Web Push works on Android, and on iOS since 16.4 for apps
  added to the home screen.
- Access is through Tailscale: the phone and the machine are in one private
  network, and nothing is open to the outside.

### 5. Native iOS and Android apps — if a PWA is not enough

They are needed only if something comes up that the web cannot do: actions
right on the lock screen, widgets, Live Activities on iOS, reliable push
delivery.

- Options:
  - **Tauri 2 + Svelte:** one code base for the desktop tray, Android and
    iOS; the Rust backend can embed the `disp` library directly.
  - **Native (Kotlin/Compose and Swift/SwiftUI):** the best quality on each
    platform, but two code bases.
- For iOS: an Apple Developer account ($99 a year), for TestFlight and push
  through APNs; without it the app lives on the phone for 7 days.
- Push in native apps goes through APNs and FCM, which needs a server with the
  keys or a relay such as ntfy.

## Order and open choices

Recommended order: **tray (done) → `disp serve` → buttons in Telegram →
PWA**, and native apps only after the results of the PWA.

Decided: macOS is needed; the tray on `tray-icon` works on both systems.

To decide before the next stages:

1. Where to connect from with the phone: only from home, or from anywhere. From
   anywhere means Tailscale or something similar.
2. Which actions to allow remotely: only "remove", or "yes" too. "Yes" is
   remote execution of commands; see the requirements above.
3. What to do with the Slint shell (`gui/`) if the choice falls on Tauri:
   keeping both makes no sense.
