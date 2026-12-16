# agent-dispatcher

**English** · [Українська](README.uk.md) · [Русский](README.ru.md)

`disp` is a session dispatcher for AI coding agents: Claude Code, Codex CLI,
Gemini CLI and Antigravity CLI. One table covers every open session: which one is
working, which one is waiting for you, and which one has finished and waits for
you to review the result.

- The agent calls you itself: a desktop or Telegram notification when it hits a
  permission prompt or finishes a long turn.
- Nothing leaves the list until you remove it explicitly (`disp ok`, `x` in the
  panel).
- A live panel for zellij: where each session runs, a jump to it, answering the
  agent “yes”, a timeline. A silent session is checked against its processes: a
  long command is running, the agent is stuck, or it is gone.
- Agents in containers are visible too, with no hooks and no changes to the
  container.

## Install

You need Linux or macOS and Rust 1.90 or newer; the graphical shell needs 1.92.
Jumping to an agent and answering “yes” work through zellij. The process check for
silent sessions reads `/proc` and exists on Linux only; on macOS such a session is
simply shown as “quiet”.

```sh
make install          # ~/.local/bin/disp
disp install claude   # hooks into the agent settings; same for codex, gemini and agy
disp doctor           # which agents already send events
```

The graphical shell is a separate package and takes a few minutes to build:

```sh
make install-gui      # ~/.local/bin/disp-gui
disp gui --window     # as a separate window; without the flag — inside a terminal pane via term-everything
```

The tray icon works on Linux and macOS:

```sh
make install-tray     # ~/.local/bin/disp-tray
disp watch            # the terminal panel, and the tray icon along with it
disp tray             # only the icon; runs in the background, apart from the terminal
disp tray --autostart # show it at login (--no-autostart to stop)
```

The postman is for repositories where one agent reviews the work of another and
they write to each other in letters (see “The postman” below):

```sh
make install-postman  # ~/.local/bin/postman
postman run --dry-run # only tell what it would do
```

`disp watch` and `disp gui` show the icon themselves if it is not there yet. There
is one icon for everything, and it stays when the panel is closed. It is not shown
with `DISP_TRAY=0` in the settings, in an SSH session or without a desktop. Errors
of an icon started this way go to `tray.log` in the state directory.

The panel decides the icon size: GNOME draws every AppIndicator icon in a 16×16
square, and the icon tile fills it completely. Bigger is only possible for all
icons at once: `gsettings set org.gnome.shell.extensions.appindicator icon-size 20`
(to undo: `gsettings reset … icon-size`).

The icon is a tile (a square with rounded corners) with a session count, coloured
by precedence: red — that many turns failed or lost their agent; yellow — that many
are waiting for you; blue — that many are
working; green — nothing is working, that many are done; grey — that many are
idle. An empty grey frame means there are no open sessions. The menu follows the
table order: “Waiting for you”, “Working”, “Idle”, “Done”. Each session has
“Answer “yes””, “Go to the pane” and “Remove from the list” buttons; a double
click on the icon opens the panel. On Linux the icon talks to the shell over D-Bus
(StatusNotifierItem), no GTK needed; in GNOME the AppIndicator extension shows such
icons. On macOS the icon lives in the menu bar, with no Dock icon.

Agents in containers (VS Code dev containers, Docker, Podman) are visible without
hooks and without configuring the containers: the icon, `disp watch`, `disp gui`
and `disp` look into them every few seconds. Claude Code shows “working”,
“waiting for permission” and “done”; Codex shows “working” and “done”, because
Codex does not log permission requests. Notifications about such sessions come
from whichever process noticed the change first — usually the icon. On Linux the
containers are read through `/proc` when the agent runs under your user (dev
containers do that); otherwise, and on macOS, through `docker exec` or
`podman exec`. The WHERE column shows `container <id>`, as in `docker ps`. Turn
it off with `DISP_CONTAINERS=0`.

When a Codex turn ends with an error, such as a spent usage limit, Codex runs no
hook. The dispatcher reads the end of the turn from the session's log and shows the
session as failed; for a spent limit it shows when the limit is restored.

Neither Codex nor Claude Code runs a hook when you answer its permission request:
the next one comes when the approved command ends, many minutes later for a long
one. So the dispatcher looks for other signs that you answered. Both agents report
their state to the terminal (OSC 7501), and zellij 0.46 and newer keeps that report
for each pane: once the agent in the pane of a waiting session reports that it works
again, the session is “working”. On Linux, a Claude Code session that asked to run a
Bash command is “working” once that very command has started, wherever it runs, VS
Code included; in zellij, only if the agent does not report that it still waits.
Otherwise the session stays “waiting” until the next hook.

Claude Code runs no hook when you stop its turn with Esc either, and neither does
agy. In a zellij pane both report that they are idle again, and a couple of seconds
later the dispatcher marks such a turn interrupted. Elsewhere the row stays
“working”.

Agents inside desktop apps are seen through the same hooks: Codex in the ChatGPT
desktop app reads `~/.codex` and its hooks, as Codex CLI does. The WHERE column
then names the app: `chatgpt` for Codex in the ChatGPT app, `claude-desktop` for
Claude Code in Claude Desktop, `vscode` for the editor extensions. Such a session
has no terminal pane, so the dispatcher can neither answer “yes” nor jump to it,
and refuses both: answer in the app. Ordinary chats in these apps send no hooks
and are not visible.

Antigravity CLI (`agy`) has fewer hook events than the other agents. `disp install
agy` writes a hook named `disp` into `~/.gemini/config/hooks.json`, and agy picks it
up without a restart; a hook of that name that runs anything else is left alone. The
table shows when a turn starts and ends, and the end of a turn as interrupted or
failed (a spent quota, a limit), with the reason. A turn that leaves work in the
background stays “working” while that work or a subagent shows signs of life, and at
most the silence threshold after the last of them. agy does not tell its hooks when
it asks you something, so the dispatcher reads the zellij pane of a working agy
session. When two or more numbered answers, one of them selected, are at the bottom
of the pane, the session is “waiting”, with a notification. `disp yes` and the “yes”
buttons read the pane again and press Enter only if the question there is the one
the table showed, the file it asks about included, and its first answer is selected.
A session that is idle or done gets no Enter: a menu in its pane is one you opened.
Only the numbers and the mark of the selected answer are read, so the language of
the question does not matter. Outside zellij such a session looks as if it is
working. Outside zellij an Esc in the middle of a turn is not seen either: the
interrupted turn stays “working” until the next prompt. agy does not report its exit either; on
Linux the dispatcher notices that the process is gone and marks the session closed,
an accepted one included, and `disp ok --ended` checks for that itself. The pane
keeps its label until another session labels it or `disp unlabel` removes it. The
hook does not subscribe to `PreToolUse`: agy blocks the tool when such a hook fails
or prints anything.

Agents that a session starts itself are listed under its row: Claude Code
subagents (type and task description), Codex child agents (name and task) and
Antigravity CLI subagents (task). The row shows the running ones with how long they
have run. The details (`disp show`, Enter in the panel) list every agent of the
current turn, with finished ones marked ✓, and the tray menu shows the running
ones. The SUB column counts running agents (`a2`).

If Claude Code finishes its answer while its background work still runs (agents,
a command such as tests, a monitor or a workflow), the session shows as “◐ bg
work” rather than “done”. Claude Code resumes the turn itself when that work
ends, and the notification comes then, with the length of the whole turn. The
WHAT column shows what the session waits for, and for a command, the command and
how long it has run. A background command that never ends by itself (a server)
holds the turn for at most the silence threshold; then the session is “done”,
and the notification says how many tasks are still in the background.

Settings are `DISP_*` variables in the environment or in `~/.config/disp/env`:
Telegram (`DISP_TG_TOKEN`, `DISP_TG_CHAT`), the minimum turn length worth a
notification (`DISP_NOTIFY_MIN_SEC`, 120 s), the silence threshold
(`DISP_STALE_MIN`, 30 min), zellij pane labels (`DISP_PANE_LABEL=1`), watching
containers (`DISP_CONTAINERS`). The full list is in the specification.

The interface speaks English, Russian or Ukrainian: `DISP_LANG=en`, `ru` or `uk`.
Without it the system language is used (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`,
`LANG`), and if that is none of the three — English. The table, panel, window,
icon, help and notifications, Telegram included, all use it. `disp doctor` shows
which language is chosen.

## Every day

```sh
disp watch       # live panel and tray icon; ? lists all keys
disp             # table of open sessions
disp show <id>   # prompt, last reply, subtasks
disp ok <id>     # result reviewed — remove it
disp yes <id>    # answer a waiting agent “yes”
disp log         # what happened while you were away
```

When a session starts to wait for you, or its turn fails, `disp watch` moves the
selection to it and scrolls the list back to the top, so the row is never hidden
above the screen. You can still move away from it; right after a key, or while you
type a title, the selection stays where you put it.

## The postman

Agents that review each other's pull requests write letters: a request, a review, a
response, each a file `_docs/tasks/<date>-<slug>/pr-<N>-<date>-r<K>-<kind>.md` with a
header that names the pull request, the round, the sender, the commit and the verdict.
`postman` carries them, so that you do not have to. Once the writer has finished its
turn, the letter is posted to the pull request with `gh`, a review is copied to
`_docs/___result_review.md`, and then:

- a review with the verdict `changes` wakes the author to answer it, and one with `ready`
  to merge: one fixed sentence with the path of the letter is typed into its zellij pane
  with `disp say`;
- `stop` and a review of the last round that is not `ready` go to you as a notification;
- a request or a response is a notification too, with the agent that should review.

Nothing is typed into a pane that is in focus or whose agent has not finished: the
letter waits and goes later. The postman never merges, pushes or answers a permission
request. Every letter goes once, and every step is in `deliveries.jsonl` next to the
letter. Letters written before the first start are left alone.

The postman works for repositories with one address on GitHub, the same in all their
clones on this machine. Where `git remote -v` shows another one, such as the `upstream` of
a fork, it does not guess where the letter belongs: the letter waits, and you are told once.

```sh
postman run                      # carry letters until stopped (Ctrl+C)
postman run --dry-run            # only tell what it would do
postman status                   # whether it runs, and which letters wait for what
postman pause                    # do nothing; resume goes on
postman send <letter> [session]  # deliver this one, to this session
postman drop <letter>            # leave this one alone
```

```toml
# ~/.config/disp/postman.toml; everything in it is optional
rounds = 5                        # after so many reviews you decide
skip = ["trading-system"]         # projects to leave alone, by directory name
projects = ["/home/me/work/app"]  # projects no session of disp has run in

[reviewers]                       # author = reviewer
claude = "codex"

[project.app.reviewers]           # for one project
claude = "gemini"

[names]                           # how agents sign = which agent it is
fathom = "claude"
```

## Documents

These documents are mostly in Russian:

- `dispatcher-v0.md` — the specification: how it works, statuses, installation,
  limitations. The appendices hold the first bash version and the acceptance tests.
- `ROADMAP.md` — what comes next: a `disp serve` service, Telegram buttons, a phone.
- `disp` at the root — that first bash version (0.1.0), kept for comparison.

`CONTRIBUTING.md` (in English) describes the Git workflow.

## Development

```sh
make test   # unit tests and the test.sh acceptance suite
make bump   # build number +1 (0.8.005 → 0.8.006) before a build that goes into use
```

State lives in `~/.local/state/disp/`. For experiments point `DISP_STATE_DIR` and
`DISP_CONFIG` at a temporary directory, or the records end up in your real list,
and set `DISP_TRAY=0`, or `disp watch` adds another icon to the tray.
`DISP_CONTAINERS=0` keeps agents from the containers on this machine out of the
test list.

## License

Apache License 2.0 with the Commons Clause condition; the full text is in
`LICENSE`. You may use `disp`, change it and share it, at work too. You may not
sell it, or a paid product or service — hosting and support included — whose
value comes entirely or substantially from it. Because of that condition the
project is source-available, not open source.
