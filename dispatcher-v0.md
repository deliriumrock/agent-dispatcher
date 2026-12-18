# Session dispatcher for AI agents — v0

> Translated on 2026-12-10 from the Russian original, which is kept unchanged in
> [dispatcher-v0.ru.md](dispatcher-v0.ru.md) for reference and is not updated. Maintain this file.

Date: 2026-11-14. Status: the script is installed as `~/.local/bin/disp` and passes 114 checks on simulated events. A short cycle (SessionStart → UserPromptSubmit → PostToolUse → Stop → SessionEnd) has been checked on live Claude Code 2.1.325 and Codex CLI 0.168.0.

## What it solves

It started with a forgotten macOS build: the task was given, and nobody picked up the result. A status board does not prevent that, since someone has to look at it too. Two things do, and v0 is built around them:

1. **The agent calls you itself** when it has finished a long turn or hit a permission prompt.
2. **Nothing leaves the list without your explicit "remove"**. A finished session stays in the table until you run `disp ok` (the `x` key in the panel).

A live table of "what is working now and where" comes third.

## How it works

```
Claude Code     ─┐
Codex CLI       ─┼─ hook ─> disp hook <agent> ─> one JSON file per session ─> disp watch (zellij pane)
Gemini CLI      ─┤                                   │                    └─> notification (desktop, Telegram)
Antigravity CLI ─┘                                   └─> events.jsonl (log of status changes)
```

- The unit of tracking is the **session**. One agent can have any number of them, and sessions of different agents can work on one task.
- The **task** is found automatically: the name of the directory of the git repository (or worktree) the session was started in. The launch directory is recorded at the first event of the session (the `root` field), and the task does not change when the agent moves into a subdirectory or a temporary directory. Claude Code passes the project directory to the hook in `CLAUDE_PROJECT_DIR`; without that variable it is taken from the first record of the transcript. For the other agents it is the directory of the first event. In bash version 0.1.0 the task was taken from the current directory and drifted along with it.

  If the agent is started in a shared directory (not inside a git repository) and works in one of its subdirectories, the task is that subdirectory (the `project` field). It is given away by the file the agent has just written: Claude Code and Gemini CLI pass the path in the data of the write tool, Codex in the text of the `apply_patch` edit. The project is the directory on the path from the launch directory to the file that has a project marker: first a repository (`.git`) is looked for, then a manifest (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, `Makefile` and the like); of several, the one closest to the launch directory is taken, so a nested package does not become a project of its own. With no markers, the project is the directory closest to the file, not counting auxiliary ones (`src`, `tests`, `docs` and the like); such a guess does not override a project already known while the agent writes inside it. Until the agent has written anything, its current directory serves as a hint if it is inside the launch directory. Files outside the launch directory (temporary directories, settings in the home directory) and files directly in it do not change the task; neither do reads and shell commands. An agent started inside a repository stays one task — that repository. Hence the rule: one task — one worktree — one name (directory, branch, zellij tab, VSCode window). The name can also be set by hand: `DISP_TASK=nbx-142 claude`.
- **Where** — the zellij session and pane number (`zellij:dev#3`); for an agent inside an app with a window of its own, that app: `vscode` (the editor extensions), `claude-desktop` (Claude Code in Claude Desktop), `chatgpt` (Codex in the ChatGPT desktop app), `antigravity` (an agent of the Antigravity app or its editor); otherwise the terminal name. The pane number is the one in `zellij action ... --pane-id terminal_3`.
- **What** — the short title the agent itself gave the session. For Claude Code it is taken from the transcript (the `ai-title` record, after `/rename` — `custom-title`), for Codex from its list of sessions `~/.codex/session_index.jsonl`, and if there is no title there, from the title of the zellij pane (Codex puts "topic | project" there). Until there is a title, the start of the first prompt is shown. The agent does not overwrite a title set with `disp name`.
- There is one script, `disp`, in bash + jq. It both takes the events from the hooks and draws the table.

### Statuses in the table

| On the board | What it means | What to do |
|---|---|---|
| `! WAITING` | The agent has stopped and waits for a permission or an answer | Go to the pane from the WHERE column |
| `x FAILED` | The turn broke off with an error (for Claude Code, the StopFailure event) | Look at `disp show <id>` |
| `x LOST` | The session was closed in the middle of work, or the agent's process is gone (note "agent closed") | Decide whether to restart it |
| `? stuck` | Counted as working, 30+ minutes without events; the agent's process is alive but runs no commands | Go to the pane and look |
| `✓ DONE` | The turn is over, the row has not been removed yet | `disp show <id>`, then `disp ok <id>` |
| `● working` | A turn is running. If there have been no events for 30+ minutes but the agent runs a command, WHAT shows it: "command 42m: pytest -q" | Nothing |
| `◐ bg work` | The agent has finished its answer, but the turn is not over: its background work is running (agents, a command, a monitor, a workflow), and when that ends, the agent continues the turn itself. WHAT shows what it waits for, and for a command the command itself: "command 4m: make test" | Nothing |
| `? quiet` | Counted as working, 30+ minutes without events, and the agent's processes cannot be checked | Look yourself |
| `○ idle` | The session is open, there have been no tasks | Nothing |

Sorting by status: on top what needs you (waiting, failed, lost, stuck), then working and quiet, then idle, done at the end; within a group the oldest first. In bash version 0.1.0 done rows came right after the ones that need you. In the `disp watch` panel the list can be sorted by other columns too. The SUB column: `1/3` — subtasks (Claude Code only), `a2` — active subagents, `b1` — background tasks left after the turn stopped.

Example (output of a test run):

```
ждут тебя: 1 · работают: 0 · молчат: 0 · готово: 3
ID     СТАТУС     АГЕНТ  ЗАДАЧА                 ПОДЗ    ГДЕ                ВОЗР ЧТО
0c0de1 ! ЖДЁТ     codex  nbx-142                —       vscode             5м   разрешение: Bash · Проверь подпись и нотаризацию
00a1b2 ✓ ГОТОВО   claude nbx-142                1/3 ф1  zellij:main#3      6м   Собери билд под macOS и подпиши его
0c0de2 ✓ ГОТОВО   codex  site-31                —       zellij:main#7      2м   Поправь цены на странице
siond4 ✓ ГОТОВО   gemini site-31                —       закрыта            1м   Сгенерируй варианты заголовка
```

## Installation

Required: `bash`, `jq`. Recommended: `flock`, `git`, `notify-send`, `curl` (on Ubuntu everything but jq is usually installed already).

### 1. The script

Extract the script from this file (Appendix A) and put it in `~/.local/bin`:

```bash
mkdir -p ~/.local/bin
awk '/^```bash title="disp"$/{f=1;next} /^```$/{f=0} f' dispatcher-v0.md > ~/.local/bin/disp
chmod +x ~/.local/bin/disp
disp doctor
```

`disp doctor` shows what is missing and which agents have already sent events.

Optionally, run the tests on your machine (Appendix B):

```bash
awk '/^```bash title="test.sh"$/{f=1;next} /^```$/{f=0} f' dispatcher-v0.md > /tmp/disp-test.sh
bash /tmp/disp-test.sh ~/.local/bin/disp
```

### 2. Hooks of Claude Code

The simplest way is one command:

```bash
disp install claude
```

It adds only the missing entries to `~/.claude/settings.json`, leaves foreign hooks and the other keys alone, and keeps the previous file next to it as `settings.json.bak-disp`. Running it again changes nothing.

After an update that moved the program — Nix and Homebrew put every version in a directory of its own — run `disp install` again. A disp hook left by the earlier install gets the new path where it stands, so its matcher, timeout and position are kept. Disp hooks that repeat one another — the same matcher and the same command apart from the program path — are reduced to one, and the one that stays is the most durable: a stable name of this program (a link kept by the package manager, `disp` from `PATH`) before its versioned path, and that before an earlier install; disp hooks that differ in anything else, such as a `NAME=value` prefix, all stay. `disp install` takes a hook for its own only when the command is a plain call, `[NAME=value …] <program> hook <agent>` with optional redirections, and the program is disp. A hook that reaches this program by a stable name — a symbolic link kept by a package manager, or the bare name `disp` found in `PATH` — is already current and is left as it is. Commands that run something else as well, wrappers and anything with substitutions are foreign and are never changed. A settings file that is a symbolic link stays a link: the new text goes to the file behind it, and when that file cannot be written — home-manager keeps it in the read-only store — nothing is changed and the message says where the link leads. Only a missing settings file is a fresh start: a file that exists but cannot be read (no permission, a directory in its place) is never taken for an empty one, nothing is changed and the message says why. The five most recent copies of the settings are kept as `settings.json.bak-disp`, `settings.json.1.bak-disp` and so on.

The same by hand, checked by eye. `disp config claude` prints a ready block with the absolute path to the script; it has to be **added** to the existing hooks, not replace the file:

```bash
MERGE='.[0] as $a | .[1] as $b | $a + {hooks: (reduce ($b.hooks | to_entries[]) as $e (($a.hooks // {}); .[$e.key] = ((.[$e.key] // []) + $e.value)))}'
disp config claude > /tmp/disp-claude.json
jq -s "$MERGE" ~/.claude/settings.json /tmp/disp-claude.json > /tmp/claude-settings.merged.json
diff <(jq -S . ~/.claude/settings.json) <(jq -S . /tmp/claude-settings.merged.json)
# if the diff looks right:
cp ~/.claude/settings.json ~/.claude/settings.json.bak
cp /tmp/claude-settings.merged.json ~/.claude/settings.json
```

Run the manual recipe once: running it again adds the entries a second time (`disp install` does not have this problem).

### 3. Hooks of Codex CLI

```bash
disp install codex    # creates ~/.codex/hooks.json or adds to it
```

Then open `/hooks` in Codex and **confirm trust** in the new hooks. Without that, Codex silently skips them. Any change to the definition of a hook (even the path) resets the trust. Judging by the description, trust is tied to the definition, not to the contents of the script, so `disp` itself can be updated without confirming again.

### 4. Hooks of Gemini CLI (optional)

```bash
disp install gemini   # creates ~/.gemini/settings.json or adds to it
```

### 4a. Hooks of Antigravity CLI (optional)

```bash
disp install agy      # creates ~/.gemini/config/hooks.json or adds to it; `antigravity` works too
```

agy keeps named hooks side by side; disp owns the one named `disp` and rewrites it whole, hooks under other names stay. A hook named `disp` that runs anything but disp is the user's own: install refuses to touch it and says so. The hook covers five events (`SessionStart`, `PreInvocation`, `PostInvocation`, `PostToolUse`, `Stop`) with the command `<disp> hook agy >/dev/null 2>&1 || true`. `PreToolUse` is left out: agy blocks the tool when a hook of that event fails or prints anything. agy picks up the file without a restart.

### 5. Panel and notifications

The panel: run `disp watch` in any zellij pane. A summary on top, the list of sessions below: in a wide pane a table, in a narrow one (up to ~60 columns) cards of two lines each. The list updates itself when an agent sends an event.

| Key | Action |
|---|---|
| `↑` `↓`, `j` `k` | select a row |
| `Enter`, `d` | details of the selected session: prompt, reply, directory, times, subtasks |
| `a` | approve: answer the agent with the default option — press Enter in its zellij pane; only for a `! WAITING` row |
| `x` | remove from the list: you have seen the result; for a working session the panel asks first |
| `u` | bring a removed session back to the list (it is visible after `Tab`) |
| `g` | go to the zellij pane where the session runs |
| `n` | give the row a title |
| `l` | log of status changes |
| `s` | sort by the next column: status, agent, task, where, age |
| `S` | reverse the sort order |
| `t` | timeline instead of the WHAT column: what the session was busy with in the last hours |
| `+` `-` | timeline scale: 30 minutes, 1, 3, 6, 12 and 24 hours |
| `Tab` | show removed ones too |
| `?` | key help |
| `q`, `Ctrl-C` | quit |

Rows that need you are filled whole: a waiting one in yellow, a failed or lost one in red; they are visible under any sort order. The selected row is shown by a `▶` mark on the left. When a session comes to need you (it waits for you, or its turn failed or broke off), the selection moves to it and the list shows its top again, even if you had scrolled down: with the list sorted by status such a row stands on top, out of sight below a scroll. It moves there once each time the session comes to need you, so you can move away from it; a session that works again and then waits takes it anew. It counts as shown once the list has drawn it: in a terminal too small for the list it keeps the selection until the list is on the screen again. When several come at once, the selection goes to the first, and the others on the screen with it count as shown; one that another sort order keeps off the screen takes the selection at the next refresh. In the journal or the help, while you type a title or answer whether to remove a session, and for three seconds after a key, the selection stays where you put it, so a key meant for one row does not land on another. The column the list is sorted by has an arrow in its header; a sort other than by status is also named in the top line.

The top status line and the bottom line of hints are bars with a dark grey background, so that they stand apart from the list. In the hints the keys are highlighted. The "waiting" counter, when it is not zero, stands in the top bar as a yellow tile; the question about accepting a working session fills the whole bottom bar in the same colour. The bar colours come from the 256-colour palette (`BAR_*` in `src/tui/view.rs`) and do not depend on the terminal theme.

The letter keys work in the Russian keyboard layout too. `disp watch --plain [sec]` is the old table without controls; it also turns on by itself when the output does not go to a terminal.

Desktop notifications work at once if `notify-send` is there. For Telegram, create `~/.config/disp/env` (and `chmod 600` it). Enter the token yourself; it is not in this document or in the script:

```
DISP_TG_TOKEN=<bot token>
DISP_TG_CHAT=<chat id>
DISP_NOTIFY_MIN_SEC=120
DISP_STALE_MIN=30
DISP_AUTO_OK_ON_EXIT=0
```

The file is read as data, not executed; as in a shell, when a key repeats, the last line counts, and an empty value is the same as no key. An environment variable takes precedence over the file. A running tray icon, panel and window read the settings at start: after editing the file, restart them.

The interface language is `DISP_LANG=en`, `ru` or `uk` (in the environment or in the same file; the environment takes precedence). Without it the system language is used: the first of `LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG` that can be understood (`uk_UA.UTF-8` is Ukrainian); if it is none of the three, English. Everything `disp` writes is in the chosen language: the table, the panel, the window, the icon with its menu, the help, the messages of commands and the notifications, Telegram included. What is written to the session file (the title, the place, a detail such as "permission") stays in the language it was written in. `disp doctor` shows which language is chosen.

If you already have a script that sends to an ops gateway, it is simpler to point to it: `DISP_NOTIFY_CMD=/path/to/script` — it gets the text as its first argument.

What is sent and when:

- **the agent waits for you** — at once, once per wait;
- **the turn is over** — only if the turn lasted longer than `DISP_NOTIFY_MIN_SEC` (2 minutes by default), so that it does not ring on every short answer;
- **failure** — always.

A notification holds only the status line: task, agent, duration, place. There is no prompt text or code in it. Locally, the state files (mode 600) keep the first and the last prompt and the agent's last reply, cut to 300 characters.

### 6. Checking on live agents

This is the first run on real events, so first make sure the fields match the expected ones:

1. Add the line `DISP_DEBUG=1` to `~/.config/disp/env`. Raw events start being written to `~/.local/state/disp/payloads.tsv`.
2. In each agent: open a session, give a task that calls a tool, wait for the end of the turn.
3. `disp doctor` — each agent should show "last event N min ago". `disp ls` — one row per session with the status DONE.
4. If a row is missing or the status is wrong, look at `payloads.tsv` (which events and fields actually came) and `~/.local/state/disp/hook.log`.
5. Remove `DISP_DEBUG=1` and delete `payloads.tsv`: it holds full prompts and tool output.

### 7. Agents in containers

Nothing needs to be installed. `disp` sees agents in containers — VS Code dev containers, Docker, Podman — by itself: the icon, `disp watch`, `disp gui` and `disp` look into the containers every few seconds (`src/observe/`). No hooks are needed in the container, and no changes to the container settings (`devcontainer.json`, the image) either: a container can be shared by a team, and not everyone has `disp`.

What is visible. Claude Code keeps a file `~/.claude/sessions/<pid>.json` for each process, with the session id, the directory and `status`: `busy` — "working", `waiting` with the reason in `waitingFor` — "waiting for you" (a permission request in the VS Code extension too, checked), `idle` — the turn is over. Codex writes a session log `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`: `task_started` — "working", `task_complete` — "done". Codex does not write permission requests to the log, so a Codex waiting for permission looks as if it is working. Auxiliary threads of Codex (the Guardian check, subagents) are skipped. The prompt, the reply and the title come from the Claude transcript (`last-prompt`, `assistant`, `ai-title`) and from the Codex log and its `session_index.jsonl`; the task and the branch from git inside the container.

How. On Linux a container shares the kernel with the host: the agents' processes are visible in `/proc`, and their files through `/proc/<pid>/root` if the agent runs as the same user (dev containers do that: the container user gets the host uid). A container is recognised by its own filesystem namespace and the engine's cgroup (`docker-<id>.scope`, `libpod-…`, `cri-containerd-…`, `crio-…`), so agents in snap and flatpak sandboxes, which have hooks of their own, do not show up here twice. Where this does not work — a container under another user, or macOS, where Docker Desktop keeps containers in a virtual machine — `disp` asks the engine: `docker exec -u 0 <container> sh -c …` (or `podman`). Nothing is installed in the container: a short `sh` script reads the container's `/proc` and the agents' files; it needs only `sh` and the usual utilities, which busybox has too. Through `/proc` it looks every 2 seconds (the whole `disp ls` takes about 35 ms), with the engine command every 5 seconds (`docker ps` and one `exec` per container, at most 5 seconds per answer). The icon, the panel and the window look in a separate background thread and do not wait for the engine: a hung container delays neither keys nor menus. `disp ls` looks itself before it prints the table. An agent of another user is recognised by its cgroup, which can always be read, while the kernel does not let the host read its files: then its container is looked into with the engine command, and until that is done, its sessions are left alone.

Changes become the same events as those from hooks (`hook::step`): "started a turn", "waiting", "finished", "closed". So notifications, the log of status changes, acceptance and the timeline work as usual; the notification is sent by the process that noticed the change first (usually the icon), and the others see it already recorded. The WHERE column shows `container <8 characters of the id>`. A session that is no longer in the container (the agent exited, the container stopped) is closed; if the container could not be looked into, its sessions are left alone. While a turn runs, the session's time is updated once a minute, so it does not become "quiet". For Claude Code a process checked by its start time stands behind this. A Codex log is not tied to a process, so a Codex session lives while its log is being written: if the agent vanished in the middle of a turn while another Codex in the same container works, the time is not extended, and after `DISP_STALE_MIN` the row becomes "quiet" rather than working forever. Codex logs are selected by modification time, not by the day directory: the directory is named after the day the session was created, and an old session can be continued too. The process check of quiet sessions (the section on 0.8.004) does not look at such sessions: the container's process ids mean nothing on the host.

`DISP_CONTAINERS=0` turns the watching off, `DISP_CONTAINERS=exec` looks only with the engine command (for testing).

## Every day

```
disp                 table of open sessions
disp watch           live panel: row selection, acceptance, details, jump to the agent
disp show <id>       details: prompts, the agent's last reply, subtasks, directory
disp ok <id>         remove from the list: result seen; works by task name too: disp ok nbx-142
disp ok --ended      remove all closed sessions at once
disp ok -f <id>      remove an active session if it is actually dead
disp yes <id>        answer a waiting agent "yes": Enter in its zellij pane (same as `a` in the panel)
disp say <id> <text> type a message to an agent that has finished its turn, into its zellij pane, and press Enter (exit code 3: the pane is in focus, 4: not now, 5: typed, not sent)
disp name <id> ...   give the row a clear title
disp log [N]         log: what changed status while you were away
disp ls -a           show removed ones too; disp ls --json — data for your own tools
disp gui             graphical shell: in a pane, through term-everything
disp gc              delete removed records older than 7 days
disp label           label the zellij panes of open sessions: "#number title"
disp unlabel         take these labels off all panes
```

The rule all of this was started for: **`disp ok` only when the result is in your hands.** If the agent started a build in CI and finished its turn, do not remove the row but rename it: `disp name <id> "waiting for the macOS build from CI"`. It stays at the top of the list.

Protection against fooling yourself is built in:

- `disp ok` refuses to remove a session that is still working or waiting for you;
- if a removed session finishes a turn again, fails or asks for permission, it comes back to the list;
- closing a session removes nothing by itself (the switch `DISP_AUTO_OK_ON_EXIT=1` removes the row on an explicit exit, for when the list starts to annoy you).

## What has been checked and what has not

Checked by tests (Appendix B, 114 checks, all pass):

- the full cycle of Claude Code, Codex and Gemini CLI on events built from the documentation;
- several concurrent sessions of one agent, and two agents on one task;
- the hook does not get in the agent's way: always exit code 0, writes nothing to stdout for Claude, Codex and Antigravity CLI, returns `{}` for Gemini. Checked on empty input, broken JSON, a 400 KB event, missing jq, an inaccessible directory, a corrupted state file;
- 30 concurrent events of one session lose nothing;
- the settings file is not executed as shell; state files are not created outside their directory;
- `disp install` keeps foreign hooks and all other keys, duplicates nothing on a second run, repairs the path in a hook of an earlier install where it stands, leaves foreign commands that merely look like a disp hook alone, writes through a symbolic link, keeps earlier copies of the settings and does not touch a broken settings file.

One hook call takes about 40 ms in the test environment.

Not checked:

- **Claude Code: events outside the short cycle.** A live run (2.1.325, `-p` mode) confirmed SessionStart, UserPromptSubmit, PostToolUse, Stop and SessionEnd with the expected fields (`last_assistant_message`, `background_tasks`, `reason`). PermissionRequest, Notification, TaskCreated, TaskCompleted, SubagentStart, SubagentStop and StopFailure are in the settings schema of this version but have not come live yet.
- **Codex: events outside the short cycle.** The event names were checked against the codex-cli 0.168.0 binary and the documentation page (the official address redirects to learn.chatgpt.com/docs/hooks); that is where Interrupt and SessionEnd with a 3 s timeout came from. A live run (`codex exec`, after confirming trust in `/hooks`) confirmed SessionStart, UserPromptSubmit, PostToolUse, Stop and SessionEnd with the expected fields. PermissionRequest, SubagentStart, SubagentStop and Interrupt have not come live yet.
- **VSCode extensions.** The Claude Code and Codex extensions should read the same settings and call the same hooks, but I have not checked that.
- **Antigravity CLI.** The events and their fields were seen live with agy 1.5.24, in print mode and interactively, through a project hooks file (`.agents/hooks.json`). The global file `~/.gemini/config/hooks.json` that `disp install agy` writes has not been seen firing yet, nor has a subagent (`rootConversationId` different from `conversationId`), nor `Stop` with `fullyIdle` false or `USER_CANCELED`. A subagent's transcript is taken from its own events; when they name none, it is looked for next to the root one (`brain/<conversation>/…`). That layout, and what a subagent's `lastUserInput` holds, are inferred, not seen. That the Antigravity app and its editor keep transcripts under `antigravity/` and `antigravity-ide/` comes from the documentation bundled with agy.
- **Desktop apps.** That Codex in the ChatGPT desktop app runs the hooks of `~/.codex` follows from its server's environment (no `CODEX_HOME`, so the default home) and from the Codex source; no live session of the app has been seen by the dispatcher yet. Whether the Code tab of Claude Desktop runs the hooks of `~/.claude/settings.json` has not been checked.
- Notifications through `notify-send` and Telegram: the tests check only the common mechanism (through `DISP_NOTIFY_CMD`).

## Limitations of v0

- **Roo Code is not covered**: I found no ready hook mechanism in it.
- **Only Claude Code has subtasks** (the TaskCreated and TaskCompleted events). For Codex and Gemini the column stays empty.
- **"Where" is the zellij session and the pane number, not the tab name.** The hook cannot get the tab name, hence the rule "the tab is named after the task".
- **The end of a Codex session** comes as a SessionEnd event only on a normal close (or after 30 minutes idle without a client). The process check shows a killed Codex session in zellij as LOST after 30 minutes: there is no Codex window in its directory any more. In VS Code even a live session has no window, so there the row stays "quiet", and `disp ok -f` removes it.
- **Interrupting with Esc.** Codex sends an Interrupt event: the row becomes DONE with the note "turn interrupted" and waits to be accepted. Claude Code runs no hook on Esc, and neither does agy 1.5 in the middle of a command. In a zellij pane both report `idle` by OSC 7501 at once (since 0.8.041): the sweep ends a working or waiting turn as interrupted, with no notification, once that report has been the last one for two seconds and came in a later second than the start of the turn (`stopped_by` in `src/agents.rs`). A request of a background agent of Claude Code stays open: Escape stops only the turn of the session itself, the session waits for the agent with its own turn over, and it is done once the agent goes on (`keep_child_asks`). The background agents stay counted (`Session::subagents`), so a command one of them starts is not taken for the answer to a later request of the session. A session in that state is not looked at again (`stoppable`), and the journal records only a change of its status. The pane must show the session alone (`in_front`), by the records as they are under the lock. agy reports `idle` for half a second as a turn begins, in the second of its hook, and `working` replaces it, so that one does not count; an Esc within the second the turn began in is missed the same way. Outside zellij the row stays "working"; for Claude Code usually the idle notification fixes it, and if there was none, the process check shows "stuck" after 30 minutes.
- **The process check of a quiet session** (since 0.8.004) tells a long command from a stuck or closed agent, but sees only Claude Code and Codex. The hook records the Claude Code process; records made before 0.8.004 lack it and stay "quiet" until the next event comes. Gemini is always "quiet". The silence threshold is changed with `DISP_STALE_MIN`.
- **A Codex turn that ends with an error** (since 0.8.037). Codex 0.175 runs no hook when a turn ends with an error, such as a spent usage limit: no Stop, and it has no hook for errors. It only writes `task_complete` with `error` to the rollout of the session. The hooks of the session's own thread name their turn (`turn_id`, kept in `Session::turn_id`; a prompt without one clears it) and its rollout; a hook of a child agent names the child's turn and rollout, so only the session's own hooks change `Session::transcript`. Once a working or waiting session has said nothing for 5 seconds, the sweep reads the last MiB of its rollout (`Session::transcript`, `observe::codex_turn_end`) and ends that turn as the hook would have. An error makes it "failed" with the ⛔ notification: for a spent usage limit (`usage_limit_exceeded`) the detail says until when. The time is the one the message of the failure gives ("… try again at Dec 10th, 2026 9:49 AM.", or only "9:49 AM" on the day of the failure), and the detail keeps those words ("usage limit spent until Dec 10th, 2026 9:49 AM"). Codex takes that time from the answer that refused the turn and writes it as a time of the clock in its own local time, without the offset (`format_retry_timestamp` in `codex-rs/protocol/src/error.rs`). So the words name no moment here: the same words mean another moment in another time zone, and two moments in one time zone when the clocks go back. They are neither converted nor matched against the counts of tokens (`observe::failure_reset`). The counts before the failure may show another reset for the same limit. Only when the message gives no time ("try again later") does the latest count of the limit behind the failure that shows its windows give it, in local time ("usage limit spent until 10.12 11:49"). That limit is the one the message names ("usage limit for <name>"), or, when it names none, the only one still spent when the failure was written (by the `timestamp` of the record). Several limits may be spent at once, each until its own time. A later count that shows the limit restored gives no time, and a time of the counts that has passed by the sweep is left out. The words of the message stay as they are, since the moment they mean is not known. For other errors the detail is the message of Codex. A turn that completed is "done", an aborted one "turn interrupted". A session that waits for a child agent after its own turn ended with the hook (`Session::turn_over`) is not read: that end is already applied. As for other changes the sweep makes, the record must be untouched since the sweep read it and still in that turn, under the lock. The answer is kept while the rollout keeps its size; an end further back than the last MiB is not seen.
- **An answered permission request of Codex or Claude Code** (since 0.8.039). Neither runs a hook when you answer its request: the next one, PostToolUse, comes when the approved command ends, many minutes later for a long one, and the row stayed "waiting" all that time. The sweep now looks for signs of the answer elsewhere, for a session that waits for an answer to its own request alone: not a request of a child agent, which is left to the child's own turn, nor a session that waits for a child after its own turn ended. The hook keeps the moment of the request to the millisecond (`Session::asked_ms`; `DISP_NOW` takes a fraction of a second in tests), and a sign counts only from after it. A record changed since by hooks of child agents keeps that moment, and a request recorded before 0.8.039 has none and waits for the next hook. As for other changes the sweep makes, the record must be at the same revision under the lock, so a hook that came in meanwhile wins. The request is taken as answered (`Action::Answered`), with no notification, on either sign:
  - *The agent reports that it works again (zellij).* Both agents report their state to their terminal by the Program Status Protocol (OSC 7501): `blocked` while they show a request or a question, `working` while a turn goes on (Codex 0.177: `desired_program_status` in `codex-rs/tui/src/chatwidget/status_surfaces.rs`; Claude Code 2.1 as seen live, with the request in `msg`). zellij 0.46 keeps the last report of each pane and lists it in `zellij action list-panes --json` (`program_status`: the record without an `id` is the program's own, the others are its children). For a session in a zellij pane, the sweep reads that listing, once for each zellij session, at the same time as the panes of agy and by the same two-second deadline, so a zellij that hangs costs it that time once and another zellij is read all the same (`panes::reports_until`, `agents::read_zellij`). The program in the pane must name itself after the agent of the session (`codex`, `claude-code`), its own record must say `working`, and zellij must have received that report after the request. Codex writes a report only when its state or detail changes, so the `working` of an answer given right away stays the last report all through the command. The session must be the only open one its pane may show (`agents::in_front`): the report tells the state of the thread the agent shows, not of each thread. With an older zellij, or with an agent that does not report, this sign is not there.
  - *The approved command of Claude Code has started (Linux).* Claude Code runs a Bash command in a shell of its own, started by the process the hook recorded (`Session::process`), with the session in its environment (`CLAUDE_CODE_SESSION_ID`, `CLAUDE_PID`); the shell first loads a snapshot of the settings and then runs the command word for word with `… && eval '…'`. The script is split into words at its top level, the way the shell reads its quoting (`procs::shell_tokens`), and the command is the one word after the only unquoted `eval` that starts a command (`procs::claude_eval`; Claude Code quotes the `'eval'` it runs before). An `eval` in the text of the command is part of that word, so a command that only mentions another one is not taken for it. A script that does not read so for sure (a quote left open, a second such `eval`, a command substitution outside single quotes) gives no command, and the request waits for its hook. Its hooks run in shells with the same environment, but without the snapshot. A request to run a Bash command (`tool_name` `Bash`) keeps that command from `tool_input.command` as its digest (`Session::asked_command`, `procs::command_digest`: 64-bit FNV-1a, so that a record holds no command text, which may contain a secret). The shell of that very command started after the request means the request was answered (`procs::Procs::claude_command_after`), so this sign holds wherever the session runs: in zellij, in VS Code, in the Claude Desktop app. Another command of the session, of another call of the same message say, has another text and is no answer, and a request for another tool than Bash, whose command would be the same, is not looked at either: it starts no shell and waits for its PostToolUse, which comes soon after the answer. A command that a hook rewrites before it runs does not match: the request then waits for the next hook. The start time of a shell is taken from `/proc` in ticks since boot and turned into unix time by `/proc/uptime` and the clock at the same moment. A subagent of the session runs its commands in such shells too, so the sign is not looked for while one is at work (`Session::subagents`, `Session::agents`). In zellij, what the agent reports outweighs its commands: while its last report says `blocked`, whenever it came (Claude Code may report it just before its hook records the request), no command is an answer (`agents::still_blocked`). For that, the listing of a zellij is read for such a session too, even when the report cannot tell the answer, since the pane may show another session (`agents::asking`). On macOS this sign is not there.
- **Antigravity CLI** (since 0.8.034) reports neither a question it asks nor an Esc in the middle of a turn nor the end of the session. Since 0.8.035 the sweep reads the zellij pane of a working or waiting agy session instead (`zellij action dump-screen`, `antigravity::choice`). A question is two or more answers numbered from 1, exactly one of them marked as selected (`>`, `❯`, `›` and the like), at the bottom of the pane. An answer may wrap onto lines indented past its number; below the last one at most four lines of hints may follow, and no part of the prompt box (a horizontal rule, a bare prompt mark). Words are not read, so any language works, and the session shows the question line, or the answers when there is none. The question is told apart by a digest of its whole block (`Choice::key`, kept in `Session::question_key`): from the heading above the nearest horizontal rule down to the last answer and the lines it wraps onto, so the file it asks about and its preview too. Lines are taken as drawn, spaces inside them included, since they can matter (the indent of a line in a diff, two spaces in a file name); only blank lines, rules and the mark of the selected answer are left out. A moved cursor leaves the key as it is; the same words about another file, or a pane drawn anew at another width, give another key, and the question is taken anew. Every question the session starts to wait on also gets the next number (`Session::question_no`), the same question asked again included, and keeps it while it stays open. A record removed with `disp gc` and made anew counts from the start again, so a question is told by the start of its record too (`Session::started`): `disp gc` removes a record only a second or more after its last change, and the new one starts later. A numbered list in a reply has no selected item, and a request of the user echoed as `> 1. …` stands above the prompt box, which agy hides while it asks, so neither is taken for a question. A question makes the session "waiting" with the notification of a permission request (`Action::Asked`); another question in its place, even in the same words, replaces it with a notification of its own. Background work the turn waits for is kept. The session works again on the next hook event of its own, or when two looks in different seconds, by any process, find no question (`Action::Answered`, `Session::unseen`); one look could catch a redraw. An event of a child agent between the two looks leaves the question open and the first look counted. Only the session the pane shows is looked at: one whose recorded process is neither gone, nor stopped with Ctrl+Z, nor in the background of its terminal, and the only such open session in that pane. A process in the foreground of its own terminal is not enough, since a terminal multiplexer inside the pane gives each window a terminal of its own; two such sessions in one pane are ambiguous, and neither is looked at. Idle and finished sessions are not looked at, since a menu then is one the user opened. A look changes the record only under the lock, waiting for it at most 200 ms, and only if the record is still open, not accepted and at the same revision (`Session::rev`, raised by every step); a hook that came in meanwhile wins. By the records as they are under the lock, the session must also still be the only one the pane may show: another conversation may have come to the pane while it was read. A sweep reads the panes before anything else, all at once and by one deadline two seconds away: a zellij that hangs costs it that time once, and the panes of another zellij are read all the same. A pane not read in time does not count as silence, so a held turn is not ended for it; a pane zellij cannot show at all does not keep the turn. The end of a held turn for silence also checks, under the lock, that the record is open, not accepted and at the same revision, so a session removed with `disp ok` meanwhile stays removed; without the lock nothing is written, and the next sweep tries again. `disp yes` and the "yes" buttons read the pane themselves. Enter goes only to a working or waiting session the pane shows, only while a question is there, only if it is the question the row showed when you chose it, by the start of the record, the number and the key (`Session::shown_question`: the panel and the window pass the one their row showed, and an item of the tray menu carries the one it was built with; `disp yes` takes the one of the record as it read it), so a "yes" chosen for one request never answers a later one in the same words, and only with the first answer selected. All of it is decided by `panes::approve` under the lock of the state, and without the lock (busy for three seconds) no Enter goes; after the pane is read the record is read once more and must still show that question in the same place, and by the records as they are then the pane must still show this session alone, since a hook that waited too long for the lock writes without it, and another conversation may have come to the pane. So it never reaches a draft in the prompt, a menu you opened, or a question that replaced the one you read. Outside zellij a question still looks like work, and an interrupted turn stays "working" until the next prompt; in zellij agy's own report of `idle` ends it (see "Interrupting with Esc"). The hook records the `agy` process; the sweep, and `disp ok`, `disp name` and `disp label` before they select, mark the session closed once that process is gone, an accepted one too (Linux only: on macOS such a session stays open until `disp ok`). The label of its pane stays until another session labels the pane or `disp unlabel` removes it: the exit is noticed late, when the pane may belong to another session or carry a title set by hand. A turn held for background work ends after `DISP_STALE_MIN` without events and without changes of its transcript or of the transcripts of its working subagents, as a Claude Code turn held for a server does.
- **Agents in containers** (since 0.8.013) are visible without hooks, but more coarsely: Codex has no "waiting for permission", and no agent's subtasks or subagents are visible. Containers on another machine (Codespaces, remote Docker) are not visible. An agent under another user is not visible without access to `docker`/`podman`.
- **Work outside agents is not visible**: manual tasks, CI, renders. That needs a task registry (Backlog.md), which is a separate layer.

## Next

### A Rust panel with graphics

**State as of 2026-11-14: stage 1 (the core) is done.** This directory holds the Rust version (`Cargo.toml`, `src/`): the same hook and the same commands, the same file format. It passes the same set of checks (`bash test.sh target/release/disp`), prints the same as the bash version on the live state, and is installed as `~/.local/bin/disp`. A hook call takes about 2 ms instead of 48. The bash version is kept as `~/.local/bin/disp.sh`; to bring it back: `cp ~/.local/bin/disp.sh ~/.local/bin/disp`. Build: `cargo build --release`.

**Build number, the graphical shell in the main branch, build 0.8.003.** The third number of the version is now the build number and is shown with three digits: `disp 0.8.003` in `disp --version`, in the header of `disp watch` and in the header of the shell window. In `Cargo.toml` the number is written without zeros (`0.8.3`, the `[workspace.package]` section, shared by `disp` and `disp-gui`): semver does not allow leading zeros, and `build.rs` builds the string for display. `make bump` raises the number; it is raised before every build that goes into use, so that the header shows a new one is running. The `gui` branch is merged into the main one: `make install-gui` installs `disp-gui` into `~/.local/bin`, and `disp gui` starts without a path to the build directory.

The bottom line of `disp watch`: since 0.8.0 the hint has been longer, and in a pane 79 columns wide "Enter подробности" was the first to go. Now the hints are separated by one space, not two, and as the pane narrows, quit, sort, timeline and help go first; Enter stays longest. In 79 columns: `Enter подробности a принять x убрать g перейти s сорт. t лента ? справка`.

**The panel exits when its terminal is gone, build 0.8.005.** Found by CPU load: a `disp watch` left behind after a closed zellij session had taken 94% of a core for 2.8 hours. When the terminal is gone, crossterm gets end of stream or EIO when reading keys and reads in a loop, never returning to the panel loop. So the panel never checked the stop flag that SIGHUP and SIGTERM set, and even SIGTERM did not stop it. Now the signal handler gives the panel a second to exit by itself and then ends the process. A watchdog thread checks the terminal every 2 seconds (`isatty`: the kernel answers EIO to requests to a vanished terminal), in case the signal did not reach the panel. `disp watch --plain` exits when its output is closed. The check is `dev/hangup.py`: build 0.8.004 did not exit within 6 seconds in either case and took a whole core; 0.8.005 exits after 1 s on SIGHUP and after 3 s without it. In normal work the panel takes about 0.1% of a core (10 ms of CPU in 10 seconds), a hook call about 2 ms, and for Codex about 20 ms per prompt: it asks zellij for the pane title.

**A tray icon on Linux and macOS, build 0.8.006.** A separate package `tray/`, the program `disp-tray`; `disp tray` starts it in the background, in its own process group, and no second icon appears: the running one holds the lock `tray.lock` in the state directory. The icon is a circle drawn in memory, with a number in a dot font: yellow — that many sessions wait for a person (waiting, failed, lost, stuck), green — that many are done, a light blue ring — sessions are working, a grey one — none are open. The menu: a summary, the groups "Waiting for you", "Done", "Working" (up to 10 sessions each), a submenu per session with its status, place and the buttons "Answer "yes"" (only for a waiting one), "Go to the pane" (only in zellij), "Remove from the list" (only for one that is not working); at the bottom "Open the panel" (`disp-gui` as a window) and "Remove the icon". The buttons re-read the session file under the lock, like `disp yes` and `disp ok`; a failure is shown as a notification. The icon looks at the sessions directory once a second and recounts itself every 30 seconds; the menu is rebuilt only when what is written in it has changed. The `tray-icon` crate: on Linux with the `ksni` backend — StatusNotifierItem over D-Bus, without GTK and libappindicator, the main thread only waits for clicks; on macOS — an AppKit menu bar item, with the event loop run by `tao` and no Dock icon. `disp tray --autostart` writes `~/.config/autostart/disp-tray.desktop` or a launchd agent `~/Library/LaunchAgents/local.disp-tray.plist` (with the current `PATH`, or launchd will not find zellij from Homebrew). Checked on Ubuntu 26.04 with GNOME 50: the menu was read and clicked over D-Bus (`com.canonical.dbusmenu`), "yes" reached the zellij pane as an Enter, the colour followed the files; without events the icon uses no CPU (0 ms in 10 seconds), and 5 MB of memory. On macOS the code was checked only by building it (`cargo check`/`clippy` for `aarch64-apple-darwin` and `x86_64-apple-darwin`). Also for macOS: desktop notifications go through `osascript`, and the process check, finding no `/proc`, answers "unknown" — before, a quiet Codex in zellij would have counted as closed there.

**The panel and the icon with one command, order as in the table, build 0.8.007.** `disp watch` (except `--plain`) and `disp gui` show the tray icon themselves if it is not there yet; there is one icon per state directory, and it stays when the panel is closed. They do not show it with `DISP_TRAY=0`, in an SSH session (`SSH_CONNECTION`: the icon would appear on a desktop nobody sees) or without a desktop (no `WAYLAND_DISPLAY` and `DISPLAY`; on macOS there is always a desktop). The icon is started through an intermediate `sh` that exits at once: it does not become a child process of the panel and is not left a zombie when it is removed. The zellij variables are not passed to it: it behaves the same wherever it is started from. The path to the program can be set with `DISP_TRAY_BIN`. The icon menu follows the order of the table: "Waiting for you", "Working", "Idle" (idle sessions used to be missing from the menu), "Done"; the look of the icon is chosen by the same precedence — green with the number of done ones only when nothing is working. Checked: `disp watch` in a background zellij session brought up the icon with a test state, and the menu came in the new order; after the session closed, the panel exited and the icon stayed.

**A number on every look of the icon, build 0.8.008.** The icon is always a circle with the number of sessions in the group that set its colour: yellow — how many wait for a person, blue — how many are working (quiet ones count with working ones, as in the menu), green — how many are done, when nothing is working, grey — how many are idle. The empty grey ring is left only for when there are no open sessions. Blue and grey became fills, and the colours a bit darker: white digits on the former light blue and light grey could not be read at 16 pixels.

**Fixes after review and a bigger icon, build 0.8.009.** The review of PR #2 found three errors, all confirmed. First: `disp tray` started the icon through `sh -c '"$0" &'` and took the exit of the shell for success, so with a wrong `DISP_TRAY_BIN` or a file without the execute permission it wrote "the tray icon is running" with code 0. Now `disp` runs `disp-tray --detach` and waits for it: a failure to start the program itself comes back from `spawn`, and `--detach` starts the icon as a separate process, exits at once and reports the result by code (0 — started, 3 — already in the tray) and text. The icon still does not become a child process of the panel. What an icon started this way writes about its errors goes to `tray.log` in the state directory. Second: `notify::spawn` dropped the process it started without waiting for it. That does no harm to the hook, but the icon and the panel live for hours, and zombies piled up in them: every notification about a failed click, every zellij pane label. Now a background thread collects the finished process; a test starts several processes and checks that the test has no children left. Third: a path with `%` in the `Exec=` line of the autostart file. By the specification the sign is written `%%`, and that is how it is written now, but a check through Gio showed that GNOME does not load such a file at all: Gio checks the program of `Exec=` against the disk without expanding `%%`. Without escaping it cuts `%f` out of the path. There is no reliable way, so `--autostart` refuses such a path and explains why. The icon: the circle now fills the whole square (it was 42 pixels of 44), the digits are bigger (a font dot of 4.6 pixels instead of 4, 3.3 instead of 3 for "9+") and anti-aliased. More cannot be done: the AppIndicator extension draws any icon in a square of 16×16 points (`PANEL_ICON_SIZE`). Bigger is possible only through the extension's own `icon-size` setting, and that changes all its icons.

**An honest answer about starting the icon, build 0.8.010.** A re-review found the last form of false success: `--detach` exited with code 0 as soon as the icon had started as a process, before it had connected to D-Bus. Without a bus the icon crashed at once, the error went only to `tray.log`, and `disp tray` wrote "running". Now `--detach` starts the icon with a hidden switch `--detached-child` and a pipe instead of stdout. The icon, once it has shown itself or failed to, writes one line to the pipe — `ready`, `running` (the lock is already taken) or the error text — and lets the pipe go: `dup2` puts `/dev/null` in place of stdout, so `--detach` sees the end of the pipe and exits, and a late write to stdout does not break the working icon. `--detach` waits at most 10 seconds for an answer; an icon silent for longer is stopped, so that it does not appear after a failure has been reported. Without a bus `disp tray` now writes "could not start: … icon not created: D-Bus connection error: …" with code 1; on success the answer comes in ~10 ms. On macOS the icon answers from the first event of the AppKit loop, where it is created. Tests: the protocol on stand-in processes (an answer, "already in the tray", an error, a silent exit, a timeout) and the real `disp-tray --detach` without a bus and on its own `dbus-daemon` bus (code 0, the icon works after `--detach` exits, a second start gives code 3).

**The icon is a tile instead of a circle, build 0.8.011.** The circle already filled the whole 16×16-point square that the AppIndicator extension gives an icon (`_setImageContent(…, scaledSize, scaledSize)`; `icon-size` 0 means `PANEL_ICON_SIZE`), and could grow only together with all the icons of the panel. Now the icon is a square as big as the whole icon, with corners rounded at a radius of a quarter of the side (4 points of 16 in the panel): about 20% more coloured area than the circle. An empty icon is a frame of the same shape. The digits are as before. A test checks that the sides are filled whole except for the roundings, that a corner is filled where the circle did not reach, and that the filled area is at least 15% bigger than a circle as big as the whole icon. The pictures were compared by eye at 16×16 on a dark and a light panel.

**The summary in the order of the table, build 0.8.012.** The counters went "waiting · done · working · quiet", while the table and the icon menu went "Waiting for you, Working, Idle, Done". Now the order of the table is used everywhere: "waiting · working · quiet · done" — in the line above the `disp` table, in the top bar of `disp watch` (in the narrow one too: `! 1  ● 1  ? 0  ✓ 1`), in the header of `disp-gui` and in the first line of the icon menu. In the icon menu "idle" stands between quiet and done, where idle sessions stand in the table too (`Counts::line_with_idle`), and, as before, only when there are any. Zero counters stay visible, as before.

**Agents in containers, build 0.8.013.** An agent that worked in a VS Code dev container did not appear in the list: the container has neither `disp` nor hooks, and the events would have gone to the container's state directory. Changing the container settings for the sake of `disp` is not worth it — a container is sometimes shared by a team. Now `disp` looks into containers itself, from outside (the section "7. Agents in containers"): through the host's `/proc` on Linux and with `docker exec`/`podman exec` where that does not work, macOS included. Before that, it was checked what can be relied on: for Claude Code the file `sessions/<pid>.json` with `status` exists in the VS Code extension mode too, and a permission request there sets `waiting` with `waitingFor: "permission prompt"` (a run with the same switches as the extension's, and a command that needs permission); for Codex the log has the start and the end of a turn, but no permission requests. A new session field `container` marks such records: the process check does not touch them, and the observer does not override a record that hooks keep. On the live nebularix container both paths gave the same: two Claude Code sessions and one Codex session with their titles; through `/proc` 35 ms for the whole `disp ls`, through `docker exec` 565 ms including the first read of the details. Also: an empty `.git` directory (one turned up in `app-desktop`) no longer counts as a repository — git skips it too — and the task there is now `nebularix@branch`, as with hooks. The acceptance suite sets `DISP_CONTAINERS=0`: agents of the machine it runs on do not get into the test list.

**Fixes after the review of the observer, build 0.8.014.** The review of PR #8 found six errors, all confirmed. First: the Codex state was looked for by the words `task_started`, `task_complete` anywhere in a log line, and the agent's message "Checking task_complete handling" in the middle of a turn made the session "done" with a false notification; now only the exact `payload.type` after parsing the JSON counts as an event. Second: for an agent of another user `ns/mnt` cannot be read, just like `environ`, and this read came before the container was identified — the container did not get into the "invisible" ones, the fallback through the engine did not turn on, and its sessions could be closed; now the container is recognised first by its cgroup, and a denied access means "cannot see", not "not there". Third: Codex logs were selected by the day directory, and a continued old session (its log in the directory of the day it was created) was not found; now they are selected by modification time across all days, as in the script for the engine. Fourth: all Codex processes with a shared directory confirmed the life of all fresh logs, and the session of a Codex killed in the middle of a turn, while another one worked in the container, was "working" forever; now the time of a Codex session is extended only by a write to its log, and such a session becomes "quiet" after `DISP_STALE_MIN`. Fifth: a failed read of the first line of a log (not yet written in full) was remembered forever, and the icon no longer saw the session; now only a parsed line is remembered. Sixth: the icon, the panel and the window looked into containers in their own thread, and a `docker exec` that did not answer delayed keys and menus — the review measured 9.5 seconds for `q`; now one background thread per process looks, and the interface sees the changes through the session files. The same probe (a real `disp watch` in a PTY, a stand-in `docker` that does not answer `exec`): `q` is handled at once, with `docker exec` hanging. A test was added for each of the five parsing errors.

**Three interface languages, build 0.8.015.** The interface was Russian only, and the repository is going to be public. Now `disp`, the panel, the window, the icon, the help and the notifications speak English, Russian or Ukrainian: `DISP_LANG`, otherwise the system language, otherwise English (`src/i18n.rs`). Strings are translated in place by the macros `tr!("English", "Русский", "Українська")` (with arguments, as in `format!`) and `t!` (a fixed string): all three languages stand side by side, the compiler does not let one be skipped, and there are no new dependencies. The labels of the window (Slint) are set by the program through the global object `Texts`. One piece of logic depended on text: `disp install` decided whether to print a hint by the words "no changes"; now it decides by a "file changed" flag. Widths hold in all languages: status labels are no wider than the column (10 characters; "x ОБІРВАНА"), the age no wider than four (`59с`, `12хв`, `23г`, `9д`); tests check this. The Ukrainian layout: the `s` key is `і` there, and the panel understands it too. The autostart file got a description in three languages (`Comment`, `Comment[ru]`, `Comment[uk]`). The unit tests of the core run in Russian, and the other tests and the acceptance suite set `DISP_LANG=ru`; English and Ukrainian are checked by separate tests: the table, the bar and the headers of the panel, the language from the settings file and from the system, the fallback to English for a foreign locale.

**A narrow window and an English README, build 0.8.016.** The review of PR #10 found that the Ukrainian label "чекають на тебе" is longer than the Russian one, and in a window 420 px wide (the smallest is 360) the "done" counter went past the edge. Now the program decides by the window width what fits in the top bar (`header_fit` in `gui/src/main.rs`), as it already decides about the timelines: binding to the width right in the markup would make the layout calculation loop. It does not guess the needed width but takes it from the markup: invisible copies of the labels give their preferred width (`title-width`, `badges-width`, `compact-width` and others). The counters matter most: first the version, the time and the sort go, from right to left, and if it is still tight without them, the counter labels shrink to the signs `! ● ? ✓`, as in the narrow `disp watch` panel. Checked by rendering the real window in three languages at 360, 420, 640 and 960 px: all four numbers are always visible; Russian at 420 px shows the full labels without the text on the right, Ukrainian the signs with the sort and the time. The README is translated into English (the repository is going to be public); the Russian text is in `README.ru.md`, with links to each other at the top.

**A repeated key in the settings file, build 0.8.017.** After `echo 'DISP_LANG=uk' >> env` and then `echo 'DISP_LANG=en' >> env` the language stayed Ukrainian: when a key repeated, `disp` took the first line of the file, while for a shell-style file the last assignment is the natural one. The error affected any setting. Now, as in a shell, the last line counts, and an empty value (`DISP_LANG=`) is the same as no key; the environment still takes precedence over the file. A test of parsing the file and a check in the acceptance suite: `uk`, empty, `en` give `en`.

**Codex from VS Code — "?" in the WHERE column, build 0.8.018.** A Codex session from the VS Code extension showed the place "?". The hooks of such a session are run by the extension's server (`~/.vscode/extensions/openai.chatgpt-…/codex app-server`), and `disp` took it for the shared background process of Codex and looked for a terminal window with the same directory, which a session from the editor does not have. Now the hook tells who started it (`codex_host` in `src/detect.rs`): a server from the editor's extension directory gives the place `vscode`, as for Claude Code in VS Code; the shared background process, a window search as before; the agent itself, the hook's environment. The extension directory is recognised under `~/.vscode-server` too (remote and container windows), and in VS Code forks such as Cursor. A check in the acceptance suite runs the hook under a fake extension server; build 0.8.017 fails it.

**Claude in the background — "stuck" and an empty session, builds 0.8.019, 0.8.020 and 0.8.022.** A Claude Code session was sent to the background, and two extra rows were left in the list. The earlier session hung as "? stuck": Claude Code continues the conversation in a new background session, and the earlier one sends neither Stop nor SessionEnd. Claude Code only appends a last record `{"type":"continued-in","continuedInSessionId":"<new>"}` to its transcript; the process in the pane stays alive and by then shows the background session. Next to it an empty "○ idle" session appeared, with the task of the launch directory: this is the spare process `claude bg-spare --bg-spare <socket>` that Claude Code keeps ready. It reports SessionStart right at start and may never get any work. Now the hook records the session's transcript (the `transcript` field), and every sweep (`observe::sync`: the icon, `disp watch` and the window every 2 s, `disp ls` before printing) looks at the ends of the transcripts of open Claude Code sessions (`src/handover.rs`). A session whose transcript ends with a `continued-in` record is closed and removed from the list (reason `continued`); the work is visible in the row of the new one. If the earlier session has a turn again after that record (`user` or `assistant`), it is left alone. A transcript that has not changed since the last sweep is not re-read. In 0.8.019 the hook checked this on the first event of the new session; the review showed that the record can appear after that event, and then the earlier row stayed. A second review found a race: the sweep read the transcript before taking the lock, and if the session got a new turn meanwhile, it was closed anyway. In 0.8.022 the session record is compared under the lock with the one the sweep saw, and the end of the transcript is read again. SessionStart from the spare process is skipped (`under_claude_spare`): the row of the background session appears with its first real event, and a spare process without work does not get into the list. Section 15 of the acceptance suite checks both cases, with the handover record appearing after the first event of the background session; build 0.8.019 fails two of its checks.

**A turn waits for background work: "◐ bg work", builds 0.8.026 and 0.8.027.** In pane 4 Claude Code started the supremus checks as a background command, answered "a full run is under way…; I will commit after it" and finished its answer. The dispatcher showed "✓ DONE · b1" and sent a turn-end notification, although four minutes later, when the command had finished, Claude Code continued the turn by itself. At the end of a turn Claude Code passes the hook `background_tasks` — all the running background work of the session (`id`, `type`: `shell`, `subagent`, `monitor`, `workflow`…, `status`, `description`, and `command` for commands); by the description in its schema, the field exists precisely to tell "the session has finished" from "the session waits for background work that will wake it". Now tasks of any type except agents (agents are still decided by their files, `agents::waiting_for`) hold the turn: the session stays "working" with the `awaiting` mark, the `held` field says how many tasks hold it, and WHAT shows the description of the first. Such a turn — and a turn waiting for background agents — is shown with a new look, "◐ bg work" (`View::Background`, blue): in `disp`, the panel, the window and the icon menu; in the summary it counts among the working ones. Through the processes the command itself is visible too: "command 4m: make test"; if the agent's process is gone, "LOST". The continuation comes as `UserPromptSubmit` with the text `<task-notification>…` (`origin: system`): it continues the same turn — the turn time and the notification count from the person's request — and does not replace the person's last request. Without that, the final notification was lost: the rest of the work took 53 seconds, below the threshold. The `idle_prompt` reminder that Claude Code sends while it waits for input does not end a turn in the background. A background command that does not end by itself (a server) holds the turn for at most the silence threshold (`DISP_STALE_MIN`): then the sweep ends the turn — "done" and the notification "in background: N". Tasks without a type, and a number instead of a list (the old form of the field), do not hold the turn. Section 17 of the acceptance suite checks a command from the end of the answer to the notification for the whole turn, and a server; 0.8.025 fails 10 of its checks. The review of 0.8.026 found that the start of the turn was kept only if the task notification came while the turn was still awaiting: the first notification ends the awaiting, and a second one — there were two background tasks — or a notification about an old task in the middle of a new request of the person started the turn anew, so the final notification was lost again. In 0.8.027 a request not from a person in the middle of a running turn (working or waiting) continues the turn, and without a running turn starts a new one. Section 17 checks the second notification; 0.8.026 fails two checks.

**Antigravity CLI, build 0.8.034.** A session of Antigravity CLI (`agy` 1.5.24) ran in pane 1, and the dispatcher did not show it: disp had no hooks for that agent. agy runs the commands of `~/.gemini/config/hooks.json` (and of `.agents/hooks.json` in a project) at six points: `SessionStart`, `PreInvocation` and `PostInvocation` around each model call, `PreToolUse` and `PostToolUse` around each tool, and `Stop`; its validator rejects every other name. The payload is camelCase. Live runs in a scratch project, in print mode and interactively in a background zellij session, showed:

- `invocationNum` starts at 0 with every user turn, so the first `PreInvocation` of a turn is its start and `lastUserInput` its prompt. `SessionStart` comes once per conversation, right before the first `PreInvocation`; a resumed conversation does not repeat it.
- `Stop` carries `terminationReason` (`NO_TOOL_CALL`; `ERROR` with the text in `error`, seen when a quota ran out; `USER_CANCELED` per the documentation) and `fullyIdle`. The answer is not in the payload but in the transcript named by `transcriptPath`: the `PLANNER_RESPONSE` steps after the last `USER_INPUT`.
- A permission prompt sends nothing: the last event is `PreToolUse`, the next one `PostToolUse` after the answer. Enter picks the default "Yes, run command". An Esc on the prompt or in the middle of a turn sends no event at all, and neither does the end of the session.
- A `PreToolUse` hook that prints `{}` or fails (exit 127, program not found) blocks the tool. A hook that prints nothing and exits 0 does not, and `|| true` after a failing command is enough. An edited hooks file takes effect on the next turn of a running session.
- The hook runs as `sh -c` under the `agy` process and inherits its environment, zellij pane included.

`disp hook agy` now takes these events: `src/antigravity.rs` turns them into the shape of the other agents. The first model call of a turn starts it, every other event is work, and `Stop` ends it as done, interrupted or failed; with `fullyIdle` false the turn is held like a Claude Code turn that waits for background work. A failure shows the sentence of the error (`Individual quota reached. …`), not the chain of Go wrappers around it. Events of a subagent belong to the root session as the work of a child and do not end its turn. A transcript outside `antigravity-cli/` puts the session in the Antigravity app (`antigravity`) rather than in the pane the app came from. The hook records the `agy` process above its shell, so a silent session whose agy is gone shows as closed. `disp install agy` writes the named hook described in the install section; `disp doctor` lists agy. Acceptance section 18 and unit tests cover the translation, the process lookup and the install.

The review of PR #32 found seven faults, all confirmed and fixed:
- A hook the user had named `disp` was replaced. The install now rewrites the block only when every command in it calls disp for agy; otherwise it fails with an explanation and leaves the file as it was. A stable name of the program is looked for in every handler, not only the first one.
- An event of a subagent carries no transcript of the session, so the place fell back to the environment and could move an app session into a pane. The app is now read from the subagent's own transcript, and an event of a subagent keeps the place the session already has.
- A tool of a subagent turned a failed turn back into work and lost the reason. A failed turn, like a finished one, now goes on only when the session itself does; this holds for Claude Code and Codex children too.
- `MAX_INVOCATIONS`, `MAX_FORCED_INVOCATIONS` and `MAX_TOKEN_BUDGET_EXCEEDED` ended a turn as done. They are failures now, with the reason, as is any end that carries an error text.
- A turn held for background work (`fullyIdle` false) stayed working for good: the sweep skipped agy. It now ends such a turn after `DISP_STALE_MIN` without events or transcript changes; a subagent that still works keeps sending events.
- A session left after `agy` exited kept its pane and was skipped by `disp ok --ended`. The sweep now ends a session whose recorded `agy` process is gone, as `SessionEnd` would.

The re-review of PR #32 found seven more, all confirmed and fixed:
- A session found closed late took the label off its pane even when another session had taken the pane since. The label now comes off only when no other open session has been seen in that pane since, and only while the pane still carries a label of the dispatcher.
- The sweep checked the process before it took the lock and then compared only `updated`, in whole seconds, so a session resumed within the same second could be closed. Under the lock it now compares the recorded process and checks again that it is gone. An event of agy whose hook does not find its agy now drops the recorded process rather than keeping the old one.
- A held turn ended while a subagent still worked without sending events, in the middle of a tool. Subagents of agy are now listed among the agents of the session, under its row with their task, and the transcript of a working one counts as activity. A turn that ends with nothing in the background, fails or is cancelled ends the work of its subagents; a new turn keeps only those still at work.
- `disp ok --ended` read the stored flag, so it skipped a session whose agy had exited until a panel swept. It now closes such sessions itself before it selects.
- A result accepted while agy still ran kept the session open for good: the sweep skipped accepted sessions. An exited session is now closed whether accepted or not, and its acceptance stays.
- `disp install` took a settings file it could not read for an empty one and replaced it, with no copy. This was older than the PR and applies to every agent. Only a missing file is a fresh start now; any other read error stops the install with the reason.
- The process checks of section 18 assumed Linux procfs. They run where `/proc` exists; elsewhere the suite checks that no process is recorded and the session stays open.

Comments the PR adds or rewrites are in English, the crate doc included.

The third review found five more, all confirmed and fixed:
- A held turn that the sweep ended lost the recorded `agy` process, since that end of the turn has no hook behind it and the hook rule drops a process it was not given. The sweep now passes the recorded process on, so the session still closes when agy exits.
- A subagent that ended its own turn with work in the background (`fullyIdle` false) was taken as finished, and its transcript no longer counted for the held turn. Such a `Stop` is now work of the subagent. The transcript a subagent's events name is recorded with it (`SubAgent.transcript`), and the folder next to the root one is only the fallback.
- Taking a label off still raced with a new session in the pane: the lock was released before the title was read and the label undone, and any `#N …` title passed. Exited sessions are now closed in one pass under the lock of the store, and their labels come off under it too, only while the pane shows the exact label of the closed session. A hook writes its session before it labels the pane, so a new session is either seen or labels the pane after the old label has come off.
- That pass read the whole store again for every exited session: 320 of them took about five seconds. The store is now read once to see whether anything has exited and once under the lock, and the pane ownership is looked up only when labels are on. The same 320 records take 0.03 s.
- A finished subagent at work again kept its earlier task and start time. Its task and start are now renewed.

The fourth review found three more, all confirmed and fixed:
- A label could still be taken off a pane that a new session had just labelled, or put back on a pane after its session had closed. The hook ran `zellij` itself without waiting for it, the sweep held the lock of the store while zellij answered, and a hook that waited three seconds for that lock went on without it. Labels are now changed in one place, `panes::sync`. The hook starts it as `disp pane-sync <place>` instead of `zellij`, and the sweep calls it after releasing the lock of the store. Under a lock of the labels it reads the sessions recorded in the pane and decides afresh. The pane belongs to the session heard from last in it (on a tie, an open one) and gets its label if that session is open and not accepted. Otherwise the label comes off, if the pane still shows the label of one of its sessions. So the changes of a pane happen in turn, and the last one sees the last state, whatever order the requests come in. A session closed by the sweep keeps the time it was last heard from, so a session that has come to its pane since stays the later one. This applies to the hook of every agent; `disp label`, `disp unlabel`, renaming and accepting still call zellij themselves. The sweep no longer closes anything when it cannot have the lock of the store.
- With several panes in one pass, the title of a pane came from a listing made before the earlier panes were handled, so a title set by hand meanwhile could be lost. Each pane's title is now read just before the decision about it. A rename by hand between that reading and the undo, a few milliseconds, is still possible: zellij cannot undo a name only if it is still the expected one.
- A subagent given another task while its background work went on kept showing the earlier task. The first model call of a subagent's turn (`invocationNum` 0) now renews its task and start time.

The fifth review found six more faults, all in pane labels, and five of them came from `disp pane-sync` itself:
- A late close relabelled a pane its new owner had been renamed by hand in.
- A title changed just before the exit left the old label on the pane.
- Seven exits at once outwaited the shared lock of the labels, so some labels stayed.
- Two conversations updated within one second could give the pane to the earlier one.
- A pass read the whole store again for every pane.

Each of these could be fixed in turn, with a record of the label applied to each pane, a lock per pane and an order of owners. But taking a label off a pane after a late close cannot be made safe while the hooks label panes without waiting and zellij cannot remove a name only if it is still the expected one. So the label work of these rounds was withdrawn instead. The hooks of every agent label panes as before PR #32, and `disp pane-sync` and its lock are gone. A session of agy closed by the sweep or by `disp ok` leaves its pane label as it is, which is a stated limitation. The sixth fault was older than the PR: `run_with_timeout` waited for the command to exit before reading its output. A `zellij action list-panes` answer longer than a pipe holds (64 KiB) therefore ran into the two-second timeout, and the titles were lost. It now reads the output while the command runs (unit test `a_long_answer_is_read_whole`).

The sixth review found no blocker and two minor faults, both fixed:
- `disp label` and `disp name` decided on the stored records. Before a sweep, they could put the title of a session whose agy had exited onto a pane a new session had taken. Like `disp ok`, they now close such sessions first; renaming a closed session still renames its record.
- `run_with_timeout` read the output on a thread of its own. That thread stayed blocked when the command failed or timed out while a helper it had started still held its output. The function now polls the pipe itself and closes it on every return. Once the command has exited, what the pipe holds is read, and a helper is not waited for (unit test `a_helper_left_with_the_output_is_not_waited_for`).

The seventh review found no blocker and two minor faults, both fixed:
- `disp label` and `disp name` closed exited sessions only at their start, and not at all when the lock of the state was busy. An agy that exited while they ran, or one they could not close, still got its title put on a pane another session had taken. The process of an agy session is now looked at again right before its pane is labelled, in these commands and in the renames of the panel and the window. A session whose agy is gone gets its new name in the record only.
- `run_with_timeout` stopped reading at its deadline even when the command had exited in time. A caller that came back late could thus take part of the output for all of it. Once the command has exited, the rest of its output is read with a time of its own; if the pipe is not read empty within it, the call fails rather than return part of the output.

The eighth review found two more faults, both fixed:
- The unit test of a late read had the command write 49,152 bytes before it was read. On a system with a smaller pipe the command could not exit, and the test hung. It now writes 512 bytes.
- `disp label` handles a session without a title in two extra steps. It takes the old label off so that the program's own title shows, then saves that title as the session's. Neither step looked at the session again. If an agy exited in the meantime, the label of the session that had come to its pane could go, and that session's title could be saved on the closed one. Both steps now re-read the record first and need it still open, in the same place, with its agy running.

**Agents inside desktop apps, build 0.8.033.** The question was whether the dispatcher can see sessions in Claude Desktop and in the ChatGPT desktop app. An ordinary chat in either app runs on the server and sends no hooks, so it stays out of sight. An agent inside them does run hooks. The ChatGPT app (`/usr/lib/chatgpt`, 26.1120) starts its own `codex app-server` with the default home, so it reads `~/.codex/hooks.json`, and Codex runs hooks with the server's whole environment, apart from a few credential variables (`std::env::vars_os` in `codex-rs/hooks/src/registry.rs`, `is_non_inheritable_env_var` in `codex-rs/protocol/src/shell_environment.rs`). That environment carries `CODEX_INTERNAL_ORIGINATOR_OVERRIDE=Codex Desktop`; the VS Code extension sets `codex_vscode` there. Claude Desktop (6.28899) starts Claude Code with `CLAUDE_CODE_ENTRYPOINT=claude-desktop` (`claude-desktop-3p` with a third-party provider, `local-agent` in Cowork), and the VS Code extension with `claude-vscode`. Such a session used to get its place from the terminal variables, and the ChatGPT app's server passed for the shared background process of Codex CLI, whose place is looked up by a Codex window in the same directory. Either way, a session inside an app started from a zellij pane, or with a Codex window open in the same directory, got a pane that runs something else, and `disp yes` would have pressed Enter there. Now `detect::app_place` names the app by these variables before anything else: `chatgpt`, `claude-desktop` or `vscode`. Such a place has no pane, so "yes" and the jump are refused with "this session is not in zellij", as for VS Code before. The tray menu still shows "yes" for such a session and the window shows both buttons (the review of PR #30 noted it); pressing them only brings that message. The process check for a silent Codex session works as before: it finds commands by `CODEX_THREAD_ID`. Unit tests cover the variables of both agents; section 2 of the acceptance suite replays a hook of each app with a zellij pane in its environment and checks that `disp yes` refuses. Build 0.8.032 fails five of these six checks.

**A child agent asking for permission, builds 0.8.031, 0.8.032 and 0.8.036.** A child agent of Codex (Newton, `nested_qa`) asked to run a command, and the session showed "✓ DONE". Codex 0.172 runs the hooks of a child thread in the session of its parent: `session_id` is the parent's, and `agent_id` with `agent_type` names the child thread in PermissionRequest, PostToolUse, SubagentStart and SubagentStop (`codex-rs/core/src/hook_runtime.rs`). The request did reach the dispatcher and the session went to waiting, but two seconds later a PostToolUse of the parent's own tool put it back to working, and the end of the parent's turn made it done while the child still waited. A background agent of Claude Code, which also sends `agent_id`, could hit the same. Now the session keeps the open requests in `asks`, by the thread that asked: the `agent_id` of a child agent, or an empty key for the session itself, with the detail to show. Only that thread closes its request: by its next tool (PostToolUse: it got the answer and went on) or by the end of its turn (SubagentStop for a child agent, Stop for the session). A request a person typed, an interrupt, a failure and the end of the session close all of them; a request from the agent itself, such as a Claude Code task notification, does not. While any request is open, the session waits: tools of other threads do not change that, and the end of the parent's turn records when the turn ended but leaves the session waiting, without a "finished" notification. When the last request closes, the session is done if its own turn ended meanwhile, and working otherwise. The detail names the child agent, "permission for Newton: exec_command": by the name from the session's list of agents, else by the role the agent reports, else just "an agent". This is also the first time PermissionRequest from Codex came live (codex-cli 0.172.0). Unit tests cover the reported case and its neighbours: two child agents asking, a child ending its turn without running the tool, a request from the agent itself against one a person typed, and the session's own request that a child's tool does not close. Section 16 of the acceptance suite replays the report on the binary; build 0.8.030 fails four of its checks. The review of PR #27 found two errors in 0.8.031, both confirmed, fixed in 0.8.032. Whether the session's own turn was over when the last request closed was inferred from `done_at > turn_started`. A parent that went on after its Stop, with its own tool or a task notification, left that `done_at` in place, so the child's answer made a working session done. And in whole seconds a turn that started and ended in the same second looked unfinished, so the answer made a done session working. Now the session keeps this as a flag, `turn_over`: the parent's Stop sets it while a child agent waits, and so does a request from a child agent made after the turn ended; any activity of the session itself — its own tool or request, any prompt — clears it. Unit tests cover both ways of going on and both orders within one second; section 16 replays a parent going on after its Stop, which 0.8.031 fails. In 0.8.036 a Codex session stayed "waiting" after it had finished. Its child agent Meitner asked to run a command, and three minutes later its turn was aborted (`turn_aborted` in its rollout); the parent then ended its turn. Codex reports the end of a child agent to no hook, and an aborted turn runs no tool, so nothing closed the request. Now the session keeps, with each open request, the turn it was asked in (`ask_turns`, from `turn_id` of the hook; Codex writes the same id in the turn events of the rollout). The sweep finds the rollouts of the asking thread by their names, `rollout-<time>-<thread>.jsonl`, whoever started the thread, so a grandchild agent is found as well. A thread may have more than one: after a revert Codex goes on in a new rollout, `rollout-<time>-<thread>_<rollout>.jsonl`, and archiving moves them all to `archived_sessions`, which is looked at when `sessions` has none. In either folder Codex compresses a rollout it has not touched for a week into `….jsonl.zst` and removes the plain one; such a rollout is decompressed as it is read (`ruzstd`, a decoder in pure Rust), once, since it no longer grows. They are found anew at every sweep, in the dated folders from the day before the thread was made (its id is a UUIDv7). The sweep closes the request as a SubagentStop would once any of them shows the very turn of the request completed or aborted: the session is done if its own turn is over, and working otherwise. Another turn of the same thread does not count: the end of an earlier turn does not close a request from a later one, and a request stays closable after the thread has started its next turn. A thread that is only silent keeps its request, however long, and so does a request recorded without a turn. Under the lock the sweep closes a request only if the thread still asks in the same turn, so a request made meanwhile, even in the same second, stays; the count of running subagents is left as the hooks set it. A rollout is read once and then only as it grows, in pieces of 64 KiB: of a line only its first 64 KiB are kept, which hold the type of the event and its turn, so a rollout of any size costs no more memory than that: with a rollout of 64 MiB and an open request `disp ls` peaks at about 3.5 MB, as without the request, and at about 7 MB when the rollout is compressed. Unit tests cover an aborted turn, an aborted turn followed by the next one, a request newer than the end in the rollout, a grandchild, a request without a turn, a request made while the sweep waited for the lock, a reverted thread, an archived one, a rollout moved to the archive after it was read, compressed rollouts in both folders, a last message longer than what is kept of a line and a tool output that quotes the end of the turn; section 16 replays the first three and the revert on the binary.

**A Codex turn ended by its usage limit, build 0.8.037.** Codex in pane 2 ran out of its usage limit in the middle of a review, and the tray showed one session waiting for you: "x LOST · agent closed". Two things were wrong. Codex 0.175 ends a turn with an error without the Stop hook (`codex-rs/core/src/session/turn.rs`: the error is sent as an event and the turn loop breaks; only a turn that completes runs the Stop hooks), and it has no hook for errors, so the record stayed "working" until 30 minutes of silence made it quiet. Then the process check looked for a Codex window in the directory the hooks named, the fresh clone of the review under `/tmp`, while the window had stayed in the project where Codex was started, and called the agent closed. Now the sweep ends such a turn by the rollout, as failed with until when the limit is spent, and the window is also looked for in the directory Codex was started in (see the limitations). The tray used to have one yellow level for everything that waits for you, failures included, while `disp watch` showed failed and closed sessions in red. Now a failed turn or a closed agent paints the tray icon red (`Level::Alarm`, ahead of the yellow `Level::Attention`), with the number of such sessions; the menu still lists them under "Waiting for you" together with questions and hung agents. The help of `disp-tray` named the colours without the red one until build 0.8.038.

**A request answered while the row kept waiting, build 0.8.039.** Codex in pane 3 asked to run a long check, you approved it, and the row went on "waiting · permission: Bash" for six more minutes. Codex runs no hook when a request is answered: the next one, PostToolUse, came when the command ended. No process of the thread was there to look at either. zellij 0.46 had the answer all along: `list-panes --json` showed pane 3 `Working`, app `codex`, from the moment of the approval, since Codex reports its state by OSC 7501. Claude Code reports the same way (`claude-code`, `Blocked` with kind `Permission` while it asks). Now the sweep reads those reports for sessions that wait for their own request in a zellij pane and takes the request as answered once the agent reports that it works again (see the limitations). The same happened at once to Claude Code in VS Code, where no terminal reports anything: you approved a command four minutes after the request, and the row kept waiting while it ran. There the process tells it: Claude Code had started a shell for the approved command, with the snapshot of its settings, four minutes after the hook. The sweep takes that as the answer too. The review of the first version found that the report was compared with the last change of the whole record, in whole seconds: an answer given within the second of the request, which Codex reports once and never again during the command, or a hook of a child agent after the answer, left the row waiting. The request now keeps its own moment, to the millisecond. The listings were also read only after the screens of agy panes, by the same deadline, so a zellij that hung on a screen left no time for them; now both are read at once. The second round of the review found that the process sign took any command of the session for the answer: a request to edit a file, with the agent still reporting `blocked`, went to "working" as soon as another Bash command of the session started. Now the request keeps the digest of the command it asks to run, only the shell of that very command counts, a request for another tool is left to its hook, and a `blocked` report in zellij outweighs the commands. The third round found that the command was looked for after every ` eval ` of the script, the ones in the text of the command included: a command that printed `eval "printf ready"` as an example closed a request to run `printf ready`. Now the script is read word by word, and only the argument of the wrapper's own `eval` counts, whole.

**The panel follows a session that comes to need you, build 0.8.040.** Codex in pane 3 began a turn, and the row seemed missing from `disp watch`: the panel was scrolled down to a finished session near the bottom, and the row, on top of the list sorted by status, was above the screen. Now a session that comes to wait for you, or whose turn failed or broke off, takes the selection, and the list shows its top again (`App::follow_alarms` in `src/tui/app.rs`). It takes it once each time it comes into alarm, not for as long as it stays there, so you can still go to another row while it waits. The selection does not move while you type a title or answer whether to remove a session, which act on the selected row, nor for three seconds after a key: a key meant for one row must not answer or remove another that took the selection just before it. A stuck session ("? stuck") does not take it: it is a guess, not a request.

The review found two faults, both fixed:
- Several sessions that came to need you in one refresh were all taken as shown when the first took the selection. Sorted by task, another one could stand off the screen and stay there. Now only the row that took the selection, and the rows in alarm that the drawing puts on the screen with it, count as shown (`App::list_drawn`); one left off the screen takes the selection at the next refresh. The selection also no longer moves in the journal or the help, where the list is not drawn.
- The pause after a key was counted from the time of the last read of the sessions, in whole seconds, so a key pressed late in a second could lose most of a second of it. It is now counted from the key itself, by a monotonic clock.

The re-review found that the row that took the selection still counted as shown at once, before any drawing. In a terminal too small for the list, which shows only "not enough room", each refresh moved the selection to the next row in alarm and took it as shown, and once the terminal grew again the first rows had been passed over unseen. Now the row that took the selection counts as shown, like the others, only when the list draws it.

**A turn stopped with Escape, build 0.8.041.** Under zellij every agent the owner uses reports its own state by OSC 7501, Hermes included (`app` = `claude-code`, `codex`, `antigravity`, `hermes`). A live check in a separate zellij session, with a temporary state, logged every report of Claude Code 2.1.346 and agy 1.5.27 through a permission request, a question, an approval and an Esc. After an Esc in the middle of a command both report `idle` at once and run no hook, and the record stayed "working". Now the sweep reads the listing of zellij for every Claude Code or agy session at work in a pane that shows it, not only for one that waits, and ends the turn as interrupted on such a report (`stopping_app`, `stoppable`, `stopped_by` in `src/agents.rs`; the end itself is `end_turn`, shared with the end of a Codex turn read from its rollout, and for agy it also stops the subagents). Two guards keep a turn that has just begun: agy reports `idle` for half a second as a turn begins, so the report must come in a later second than the start of the turn and stay the last one for two seconds. Codex is left to its rollout, which tells an aborted turn already. The listing costs one `zellij action list-panes` of about 30 ms per zellij session and sweep, read along with the panes by the same deadline.

The review found two faults, both fixed:
- The sweep decided which session a pane shows by the records it read before it read zellij, and `end_turn` checked again only the record it was about to end. A session that came to the same pane meanwhile could have its own `idle`, the one it reports as it starts, end the turn of the old one. Now the end checks under the lock, by fresh records, that the pane still shows the session alone, as the answer read from a report does (`take_answer`).
- The report had to come after the last change of the record. A late hook, of a child agent or of the tool you stopped, changes the record without beginning a turn, and the report, which does not change any more, was then never taken. The bound is now the start of the turn (`Session::turn_started`); a record without one falls back to its last change.

The re-review found one more fault, fixed: a child agent that asked for permission after the turn was stopped set the session waiting again, with its own turn over, and the same `idle` report, still the last one, ended the turn again and cleared the child's request. A session whose own turn is over (`Session::turn_over`) is no longer looked at. A late hook of the stopped tool itself, after the turn ended, still sets the session back to work, and the same report ends the turn again: the agent is idle, as it reports.

The next re-review found that this held for one order of events only. The end of a turn read from a report went through the same step as Codex's interrupt, and that step closes every open request. When the child asked before the sweep first read the report, or when a late hook of the stopped tool cleared `turn_over` after the child asked, the sweep still ended the turn and removed the child's request. Escape stops only the turn of Claude Code itself, and its background agents go on. Now the requests of child agents stay open whatever the order (`keep_child_asks` in `src/agents.rs`), and only the session's own request is declined. The session then waits with its own turn over, as after a `Stop` with a request open, and is done once the child goes on. agy is unchanged: Escape stops its subagents with the turn.

The review after that found that the same step also set the count of running child agents (`Session::subagents`) to zero. The background agents that go on vanished from the SUB column, and the check of a later request by the commands of the session (`answerable_by_command`), which holds off while an agent of the session may run the same command, took a command of such an agent for the answer and closed the request. For Claude Code the count now stays as it was when Escape stopped the turn.

**`disp say`: a message to an agent that has finished its turn, build 0.8.042.** The first part of the postman, which carries the letters of the agent protocol between the agents so that the owner no longer has to: it wakes the author of a pull request when a review comes, by typing a fixed sentence that names the letter into the author's pane. `disp say <id> <text>` does it for exactly one session (`panes::say`). The text goes only to a session that is done, open, and alone in front of its pane (`agents::in_front`, so not after its recorded process has gone). The pane must still run the agent itself: by `pane_command` in `zellij action list-panes -j`, the foreground program, without its directory, is the agent's name, or node runs the agent as its script. Before the script only `--no-warnings` and `--max-old-space-size=…` may stand: after any other option (`--require <module>`, `--eval=<code>`) it is not certain which word is the script, and the pane is refused. So neither a shell the agent left behind, which would run the text as a command, nor an editor with a file named after the agent gets it. A pane whose command has exited and that zellij holds is refused too: Enter there would start the command anew, and `terminal_command`, what the pane was started with, says nothing of what runs there now. The agent must not report by OSC 7501 that it works or is blocked, and no zellij client may have the pane in focus (`zellij action list-clients`): a person may be typing there. The text is one line without control characters, at most 1000 characters, and is pasted with `zellij action paste -p <pane> -- <text>` (bracketed paste, and `--` so that a text that begins with a hyphen is not taken for an option of zellij, which would print its help and type nothing); Enter follows 300 ms later, as `write 13`.

All of this is checked twice, right before the paste and right before the Enter (`panes::clear_to_type`): the record, which must still be the one read at the start (`Session::rev`) and still that of a session done and open, the end of the transcript, the other sessions of the pane, then `list-panes`, and last `list-clients`, since a person changes the focus at any moment. Each time it happens under the lock of the state, and the lock is held until the key is typed. A hook waits three seconds for that lock and then writes without it, and it may have spent most of them behind another holder. So a writer that has to wait holds a shared lock on the directory `sessions/` for as long as it waits or writes without the lock of the state (`Store::announce`), and `disp say` types only under a lock of the state taken when nobody held that one (`Store::quiet_lock`). Nothing is created for it and nothing has to be cleaned up. The three seconds of a writer count from the moment it can be seen, and one that has neither the lock nor the sign must not write: `Store::lock` gives it an error, the hook puts that into `hook.log`, and a command says that nothing was saved. Those that wait go first, and one that comes later has its three seconds before it, while the check must be over in one second and the typing in two. The slow look-up of the zellij session (`list-sessions`) comes before the lock, and the lock is free for the 300 ms between the paste and the Enter, so a hook of another session is not held up and does not stop the Enter.

Not every change of a record makes a new revision: when Claude Code sends a conversation to the background, the sweep closes the old session (`src/handover.rs`) and leaves `rev` as it was, while the pane, with the same program in front, now shows the new one. So both checks ask anew whether the session, as its record is now, may be typed into (`sayable_session`). The record can also be behind: the sweep runs only while something shows the list, and it leaves an accepted session alone. So both checks read the end of the transcript as well (`handover::moved`), first and once more after zellij has answered, as the lock does not hold it, and a conversation that has moved gets nothing: code 1 before the paste, 5 after it.

A hook of 0.8.041 or earlier does not show that it waits, and one that runs while the file is replaced goes on with the old version. So `make install` ends only when the hooks that were running are gone (`disp drain`, ten seconds at most, then an error). Since 0.8.043 disp itself looks for them (`src/running.rs`; before that a script did, and it missed a hook of an agent it did not know that was started by a link with another name). A hook is a process whose executable is `disp` and whose first argument is `hook`, whatever it was started as and whatever the agent. On Linux the executable is read from `/proc/<pid>/exe`, also once its file is replaced; elsewhere `ps` gives the path the program was started by, and a link is followed. When the system does not list the processes, the command ends with an error too: no list is not "no hooks". The panel, the tray icon and the window of an earlier version go on until they are restarted, and their sweep can close a session without the lock of the state, after waiting three seconds for it. The installation does not wait for them but names them with their versions, which each tells itself: on Linux the very program that runs is asked (`/proc/<pid>/exe --version`), elsewhere `lsof` tells the file each process runs, and so the name of the program too, whatever link it was started by and whether that link is still there. The file tells the version only if it has the device and the number `lsof` gives and has not been written since the process started: another file may have been put in its place. When `lsof` does not list the calling process itself, nothing is known, and nothing is typed. The libraries of a process do not tell its program: on macOS `lsof` lists them too, and once the program has been replaced they may be all it lists. So among the files of a process there must be a program: one that begins as a program does and not as a library (`MH_EXECUTE`), or one of disp. Its beginning is read only from the file with the device and the number `lsof` gives: another one may lie at that path by now. A file that is gone or replaced, or is neither of the two, counts only when the process was started by that very name and it is not called as a library is nor lies in a framework or a bundle. An agent that updates itself and removes the version that still runs may therefore hold the letters back on macOS until it is restarted: the postman would rather wait than take an old `disp` for something else. Processes for which there is none are asked about once more; one that still runs and whose file stays untold may be any program, so it counts as an old one, under the name it was started by, unless neither the file at that path nor a link on the way to it has changed since the start: then the path tells the program. A process whose file the system hides from its own user (`ssh-agent`) is passed over, as in `/proc`. One that does not tell its version counts as old. The order of an upgrade is: install, restart the panel, the tray icon and the window, and only then send messages. The postman checks by itself that no process of 0.8.041 or earlier is left before it types anything.

One message at a time goes into a pane: `disp say` holds `typing.<place>.lock` in the state directory from the first check to the end (`Store::typing_lock`; the place is written as it is, only `/` and `%` by their codes, so two places never share a lock), and a second call for the same pane ends with code 4 and types nothing. Without this, two calls could both paste in the 300 ms when the lock of the state is free, and the agent got one prompt of two messages and an empty Enter. After the Enter the pane is kept until the agent's hook changes the record, for two seconds at most: until then the session still looks done, and the next message would go to an agent already at work.

What zellij shows cannot be held. A client that focuses the pane, or a program that changes in it, after zellij answered and before it takes the input is not seen. This holds for the paste and for the Enter alike, and lasts as long as the two calls of `zellij` around it, 20 to 40 ms each on the owner's machine, longer under load.

The exit code tells the caller what to do:
- 0 sent;
- 1 impossible: the session is closed, its turn failed, it is not in zellij, zellij lists its sessions without this one, or the pane shows another program or another session;
- 2 a wrong call or text;
- 3 the pane is in focus; nothing was typed, so try again once the focus has left;
- 4 not now: the agent is not done or reports that it works, the session changed while it was looked at, another message is being typed into the pane, the list is busy, or zellij did not answer; nothing was typed;
- 5 typed or maybe typed, not known to be sent: zellij did not confirm the paste or the Enter, or the check before the Enter failed (the focus, the session, the program in the pane, the agent's report); the text may wait in the prompt, and calling again could add it twice.

Section 19 of the acceptance suite checks each case with a stand-in zellij that runs a step of the test at a chosen moment: a prompt submitted while the zellij session is looked up, a hook waiting for the lock while the panes are read, a hook that had waited behind another holder, a zellij slow under the lock; with the paste, a prompt, a focus, another program, a held pane, a request of the agent, a hook of another session; a paste and an Enter that fail; two messages at once for one pane, for two, and for panes of two zellij sessions with names alike, and one right after another. A live check typed through `disp say` into Claude Code 2.1.346, Codex 0.177.4 and agy 1.5.30, each done and out of focus, and each took the line as one prompt; while Claude Code ran a command, `disp say` refused with code 4. A draft left in the agent's prompt is not looked at: the text is added to it and goes out with it, as the owner accepted.

**The postman, build 0.8.043.** A program of its own (`postman/`, a member of the workspace on top of the library; `disp` works without it) that carries the letters of the agent protocol. It does not follow the event journal. Every three seconds it compares the mailboxes, `_docs/tasks/*/` of the projects in which disp knows sessions and of those in which a letter waits, with the delivery log, and takes the next step of every letter that is not done (`carrier.rs`). So it does not matter which events it saw, or whether it was running when the letter came, and the journal, which `disp gc` cuts, needs no position. All working copies on this machine that have the same address are one project with one mailbox: they have the same pull requests. The postman carries letters only for a repository that has one address away from this machine. Which of several `gh` would take depends on its order of remotes, on `gh repo set-default` and on settings that a linked working copy (`git worktree`) may have of its own, and a wrong guess shows the letter to strangers. So every address counts that `git remote -v` tells, those only pushed to included, and the one `gh` was told to use: in the working copy the letter lies in, in those on this machine it was cloned from, and in the main working copy of each of them. Git does not tell where the main one is when its git directory lies apart (`git init --separate-git-dir`), but in that directory itself the same settings hold, so git is asked there. When git does not answer for one of them, the address of the repository is not known, and the letter waits (`repository`). One whose `.git` cannot be opened is such a repository, and not a part of the one around it. With a second address the letter waits (`addresses` in the queue) and the owner is told once; they leave one of them, or pass the letter on and drop it. The same holds when two mailboxes have different addresses and GitHub tells that both lead to one pull request, as with an alias of `ssh` or a former name: each of them has only a part of the letters. That it was so once, as the log tells, is only a reason to ask: GitHub is asked again for every letter, before the owner is told, and for one that waits again and again, also where its own address leads. `gh` runs where the address is, which for a clone of a directory on this machine is the repository it was cloned from. A repository without any address has no pull requests: a letter there that lies elsewhere too is a copy, and any other waits for the owner. Projects that only run in a container are named in `postman.toml`.

An instruction to merge must not go out past a `stop`, so what nobody knows holds a letter back (`Carrier::doubt`): it is posted, and goes to nobody. Such is a later letter with the same number in a mailbox that may be of the same repository while nobody knows its pull request (several addresses, none, GitHub or git silent; `newer` in the queue). What GitHub told of the address of that mailbox once, to this postman or an earlier one, does not count: it is asked again for this letter, and once more right before the typing. Such is also a letter that cannot be opened (`unread`). A task folder that cannot be looked into, and a log in one that cannot be read, hold more: they may tell that the owner has dropped this very letter, or the one that would end it. Until they can be read the letter is not even posted, and it does not end for another one, also when the owner has sent it past them: that was for it to go out. The same holds for a request or a response later than the one that tells who the author is. After ten minutes the owner is told, once for a letter, and `postman drop` of what is in doubt lets the other one go. A record of a session that is there and cannot be read, or does not tell whose it is, holds everything (`sessions`): it may be that of the writer or the author. So does the event journal of disp when it cannot be read or a line in it is not a whole entry (`board::read_journal`): nobody knows which session that line was about, so the owner puts it right or removes it. `disp log` still passes over such lines. The delivery log holds its letters in the same way (`log`), since the line may tell that a letter went out or was dropped; only an entry that breaks off at its very end was cut off, and is passed over and written over, as a step is taken only once the line before it is there. One that is whole and not in order holds the letters, with or without the end of its line. These are told once for all letters, after ten minutes, as is a record that cannot be read while no letter waits: the project of one that has come may not be known. `postman status` names them too. A letter that the owner has sent and that waits is in the queue before the command ends, one that has just come is there while its file settles (`writing`), and the files of letters that have not ended by the log lead to their projects too. A letter that waits stays in the queue also when the session that led to its project is not known any more, until its file is known to be gone or what it says now has been dealt with: while the file has just been touched, or cannot be read, the entry stays as it was. The queue may be all that tells where the letter lies, so a `queue.json` that cannot be read holds everything too (`log`).

A letter is a plain file right in a task folder, with the exact name of the protocol and a header that agrees with it (`letter.rs`); anything else named like one is brought to the owner once, a symbolic link included unless it leads to a letter in a mailbox. It is read when it has been left alone for five seconds and the turn it was written in is over: every session of the signing agent that was in a turn then may be the writer, so all of them must have ended it, but for those at work in another repository. A clone is the same repository (reviews are done in fresh clones) when it has that one address and no other. Git itself is asked for the remotes (`repository.rs`), so its whole syntax, `include` and `insteadOf` count, and for the git directory, wherever it lies; its answers are used for one letter and then asked for anew, since no file tells when they have changed; of an address the host, the path and an unusual port or `ssh` user count, the rest does not. Another repository is one that has neither the name of a remote nor a first commit in common with the project: the same name on another host may be an alias of `ssh`, another name that of a renamed repository, and the same history that of a fork. A history that was cut off when it was cloned (`--is-shallow-repository`) tells nothing, and replaced parents (`git replace`) do not count. A session that works outside of any repository, in one that tells too little, or in a directory that is gone may be the writer too. The path of a directory in a container tells nothing; `docker inspect` (or `podman inspect`) tells which directory of this machine is shown there (`container.rs`), and without an answer the session may be the writer. While git does not tell which repository the letter itself is in, the letter waits. What a person adds while the agent works does not end a turn. Letters older than the first start are left alone: they have been carried by hand.

The steps, each in the log before the next:
1. The comment on the pull request, `gh pr comment --body-file`, with a signature line made of the header. The comment ends with a mark that GitHub does not show, the digest of the letter. First the comments from the owner's account are read, since GitHub may take a comment without confirming it and agents may post by themselves. One with a mark is this letter if the digest is the same; one without must have the same kind, round and commit and the same text.
2. A review is copied to `_docs/___result_review.md`, unless a newer file is there, or one that cannot be opened. A letter there is as old as the log tells, whenever it was copied.
3. A letter that a later one of the same pull request has overtaken ends here; of two of one kind and round the one written later counts, of two written at the same moment the one with the later date in its name (`letter::rank`, the one order for all that asks which letter is later), and one the owner has dropped does not count at all. The folder a letter lies in tells nothing. One of a later round or kind counts by its name alone, also when its header is not in order, it is only half written or it cannot be opened: what it says is not known, and it may be a `stop`. A copy is as old as the earliest file with the same digest, also when that file is gone: the log keeps when each letter was written. A letter is the same one by the name of its file and its pull request, in whatever folder or clone. Until it is posted it may be written anew. GitHub takes its time, so right before every step everything a letter is judged by is looked up as if for the first time (`Carrier::go_on`): which mailboxes there are, what addresses they have, the letters of the pull request in all of them, and the sessions. The time of each file belongs to that, since it tells which letter is the last one, and so do the logs in the task folders. When anything differs from what was read before, nothing is done (`changed` in the queue), and the next look takes it all as it is then. An end is such a step too (`Carrier::end`): a letter does not end as overtaken by one that went away while GitHub was asked. Whether the writer's turn is over is asked again too, and since git is asked where the sessions work, their records and the event journal are compared once more after that. Changed after it was posted, it goes to the owner, whatever the times of the files and whatever copies of the posted one there are. While files of one name hold different things and none of them has been posted, the owner chooses (`postman send <letter>`) or removes the others: the times of the files do not tell which one counts, since a copy may be newer than what it was made of. Once the owner has sent one, the others they were asked about end without another word. Nothing ends a letter by what GitHub told at an earlier look: that its address still leads to this pull request, and whether that one is open, is asked first (`Carrier::confirm`). Only what the log alone tells needs no such question: the last word of the owner, and a typing that was cut off. A later letter that went out, or that the owner has sent, has overtaken this one also when its file is gone: the log tells of it (`Ledger::out`). A line `posting` alone does not tell that it went out: GitHub may have refused the comment. Then the comments on the pull request, asked for at that look, tell whether it is there, and one that is not has overtaken nothing. A comment of the postman tells by its mark. One without a mark, posted by an agent, is the letter only with the same kind, round, commit and text but for blanks, so the line keeps the commit and the digest of the text (`gist`) for the time when the file is gone. An earlier build did not keep that: then a comment of that kind and round leaves it open, and the earlier letter waits (`newer`). So does one that was written anew after such an attempt, for the owner to choose (`versions`). The comment goes to the address GitHub gave for the pull request it was looked for on, not to a number in whatever repository the settings lead to by then. `changes` before the last round wakes the author with `disp say`, to answer, and `ready` in any round, to merge; everything else is a notification, which names the verdict. Right before the typing GitHub is asked anew, since a letter may have waited for hours: nobody is woken for a pull request that is closed. Whom the letter is typed to, and whether nothing old of `disp` runs, is settled only after that answer, by the branch the pull request has then; the programs are looked at last, after git. The sentence for `ready` names the reviewed commit and section 7 of the protocol. Whether the head is that commit the postman does not check: the author fixes the small findings of such a review (P3) without another round, so the head may rightly be ahead, and only the author knows with what.

A letter is known by the SHA-256 of its file and by its pull request. GitHub tells which pull request that is before anything else is done with the letter: by an identifier that stays the same when the repository is renamed or moves to another owner, and that the log keeps. So nothing goes out a second time because the address has another form now, and two letters that are the same to the last byte, in the repositories of two owners, go out one to each. A file that was carried stays so whatever becomes of the address of its repository, and so do its copies. Before the first step of a letter, and whenever another copy has come, GitHub is asked where the copies lead at that moment, and each gets a line of its own (`seen`) that names the file it is a copy of, and from then on they share what became of the letter. A copy in a clone of which nobody knows the pull request only may be one, and gets a line without that name: when it leads to another pull request later, the owner is asked. The log that lies in a task folder goes with it, so the letters of a working copy that was copied as a whole are known, too. What the owner does with a copy at another pull request is a matter of that copy alone. One that was half way when its repository began to lead to another pull request waits (`elsewhere`) until it leads back or the owner tells where the letter belongs. The log is asked by the pull request, so what became of one letter says nothing of another that is the same. When GitHub was asked anew about an address and did not answer, what it told before does not count: the pull request is not known, so nothing becomes a copy by it, and a letter that only may be one keeps its own address in the log and goes out by itself once GitHub tells that it is another. What lay in a file while that was about another pull request is another letter, not an earlier version of this one. Only when nothing has been done with a letter yet and the file of one that is the same is gone may it be that one, moved: with the same pull request it is, with another one the owner is asked. The log is kept twice, with the state of the postman and as `deliveries.jsonl` in the task folder, and both are read, so a copy of a letter is known again, and either log may be lost or behind. That of a task folder is read also when no letter lies beside it any more, since it may tell of one that is gone, and before each step it is compared with what was read, by all that is in it and not by its length or time, as is the log of the state; one that cannot be read holds the letters of its project (`unread`, and `log` for those in the same folder): the lines are numbered, those of all letters together, and read in that order. Around `disp say` a note stands in the state with what the letter was known by then and the number its next line in the log would get. That number tells this attempt from an earlier one. A note without a number, and times in seconds, are from the first builds of the postman, and are read as what they were. The next postman turns the note of one that was killed while it typed into a line of the log (`typing`), under the file and the pull request the letter had, before it looks at any letter. So that letter is taken as typed and unconfirmed, as with exit code 5, and left to the owner, before GitHub is asked anything and wherever the repository leads by then, and no other letter that is the same uses that up. A line `posting` stands in the log before the comment, for the same reason. Exit codes 3 and 4 mean another try, in five seconds at first and in thirty once the letter has waited for long, with one notification for the letter. A notification counts as sent only once a program took it (`notify::deliver`), and Telegram only when its server did not refuse it (`curl --fail`); until then the letter stays in the queue. After a crash in between it may come twice.

The author is the open session that wrote the latest request or response, by the same order of letters, also when the file of that one is gone: the log keeps who signed each letter (`from`), and one that an earlier build logged without that holds the letter until the owner sends it (`unread`). So does one that the owner has sent or dropped while GitHub was silent (`newer`): it may be the last one, or not. It is the one of the signing agent that, by the event journal, was in a turn when the file was written, or the one its conversation has moved to. A session in a clone counts as one in the project; when one of those at work then is a session of which nobody knows where it works, and none is on the branch of the pull request, the owner is asked. Who it is is settled before whether it can be typed to: while it works, has failed, or its pane shows another session, the letter waits for it and goes to nobody else. A session may make a pull request from one branch and go on with another, so the head branch (that of the record, or the one the working copy has now) decides only when the journal does not: it does not reach back that far, the session is closed, or several were at work. With several left, or when one of those at work is closed and another is open on a different branch, the owner chooses (`postman send <letter> <session>`), and the choice holds while the session is busy. When two agents have signed the latest one, with the same time and the same name of the file, neither is taken for the author, and the branch decides. An agent is never woken by its own review, and the settings may not name an agent as its own reviewer.

`postman send` is an act of the owner: it also works while the postman is paused, after the last round, for a letter that ended without the author and past whatever the letter is judged by at that moment: a later letter of the pull request, another version, one nobody knows the pull request of, a folder that cannot be looked into. What lies in a mailbox of another pull request, or of another repository, is not part of it. The log keeps what that was (`past` in the line `asked`), each letter by the name of its file and its digest. While the letter still waits, anything else that comes holds it or overtakes it as it would any other letter, be it a letter that came in the same second, one written anew, or one in a mailbox that GitHub told to be about another pull request at that moment. The last word counts: sending a letter takes back an earlier one of the pull request, or another version, that the owner has sent and that has not been delivered yet. The log alone tells that (`Ledger::overruled`), so it holds in whatever mailbox the two lie, by whatever address, and also once the file of the later one is gone, until the owner drops that one. Both words count for the pull request the letter was about at that moment: what they send or drop at another one, also of a letter that is the same to the last byte, changes nothing here. When GitHub had not told that pull request, only what the postman did with the letter next tells it. The address does not, be it the very one of the earlier letter: wherever it leads now and has led before, it may have led elsewhere at that moment. So the earlier letter waits (`newer`) until the owner sends it once more, or drops the later one again, and `postman drop` says so in such a moment. Sending the later one again settles it too: once that has gone out, it has overtaken the earlier one, whether the owner had sent that one or it waited by itself. One that is the same as a letter dropped then, and comes into another clone with that address, is asked about (`elsewhere`), unless GitHub tells that it is a copy of the one that is still there. It is not taken for done while GitHub is silent. A mailbox without an address tells of no pull request at all, so there a drop is about the file, and lets the other letter go. It does not type into a pane in focus all the same. `--dry-run` only reads, from disp and from GitHub, and keeps its own state, so nothing it would have done counts as done.

The laws are checked by `postman/tests/laws.rs` with stand-ins for `gh`, `git`, `disp`, `zellij` and the list of processes (`DISP_PROC`). Every stand-in fails on a call the postman has no business with, and each test ends by checking that there was none.

**Hooks after an update: `disp install` repairs instead of adding, builds 0.8.028, 0.8.029 and 0.8.030.** A hook holds the canonical path of the program, and `disp install` used to recognise its own hook only by that exact command. Under Nix and Homebrew the path changes with every update, so a second `disp install` added a second set of hooks: while the old program was still there every event was handled twice, Telegram notifications included, and once it was collected every event ran a hook that failed with 127 (PR #24). Now `disp install` reads the command the way a shell would and takes it for its own when it is a plain call `[NAME=value …] <program> hook <agent>`, redirections allowed, whose program is disp. Such a hook gets the current path in place: only the program word changes, so the matcher, the timeout, other keys and the position stay. Disp hooks that repeat one another — the same matcher and the same command apart from the program path, as a run of earlier installs leaves them — are reduced to one. Hooks under different matchers, or with a different `NAME=value` prefix or redirection, are separate on purpose and all stay (in 0.8.028 any second disp hook under a matcher went, so of two hooks writing to different `DISP_STATE_DIR` one was lost). Of the repeats, the most durable one stays: a stable name of this program, then its versioned path, then an earlier install. In 0.8.028 the first one stayed, so a path of an earlier install standing before a stable link was repaired and the link removed; in 0.8.029 the versioned path of the current version standing before the link still won. In both cases the next update left a hook that failed with 127. This is done for every event in the file, not only the ones this version subscribes to. A hook that already reaches this program by a stable name — a link kept by the package manager, the bare name in `PATH`, a path with `~` or `$HOME` — is current and is not touched. A command that only has a disp path among its arguments, several commands in one line, wrappers and commands with substitutions are foreign: they are never changed, and the disp hook is added next to them. The path is quoted when the shell needs it. Two more things in the same place. A settings file that is a symbolic link (stow, a dotfiles repository) stays a link and the text goes to the file behind it; before, the link became a regular file with the mode of its target. When the target cannot be written, as in home-manager's read-only store, nothing changes and the message says where the link leads. And the copy made before a change no longer overwrites the only earlier one: the five most recent copies are kept, `<file>.bak-disp` being the newest and `<file>.1.bak-disp` … `<file>.4.bak-disp` the older ones.

**Agents a session starts, builds 0.8.021, 0.8.023, 0.8.024 and 0.8.025.** In pane 4 Claude Code finished its turn and waited for two background agents ("Waiting for 2 background agents to finish"), while the dispatcher showed "✓ DONE" and the mark `b2`: the agents themselves were not visible, and the turn-end notification came although the work went on. Now the sweep (`observe::sync`) collects a list of agents for open sessions (`src/agents.rs`, the `agents` field). Claude Code puts `<session>/subagents/agent-<id>.meta.json` next to the session transcript: the type, the description, whether the agent runs in the background, and when it ends, `"finished": true`; the agent's transcript is next to it. Codex writes the log of a child agent as a separate session, with `source.subagent.thread_spawn` in the first line, holding `parent_thread_id`, the name (`Newton`) and the task path (`/root/errors`) (`observe::codex_children`); Guardian checks do not count as agents of the session. An agent without an end mark counts as working while its log has changed within the silence threshold (`DISP_STALE_MIN`). The list holds the agents of the current turn and those still working, at most 20. Working agents are shown as rows under the session in `disp`, in the panel (`└ ● general-purpose: Survey wiki · 7m`, at most four rows and "… N more agents") and in the window; the details list all of them, finished ones with ✓; the icon menu, the working ones. The SUB column counts working agents; `b` for background tasks is not shown if those tasks are these agents. At the end of a turn the hook checks whether Claude Code waits for its background agents (`agents::waiting_for`): then the session stays "working" and there is no notification — Claude Code continues the turn itself when the agents finish, and then it is the one to report the end. Working agents also count for the silence threshold: child agents of Codex send no events into the session. Section 16 of the acceptance suite checks a background Claude agent from the end of the turn to the notification, and a Codex child agent. The review of 0.8.021 found three errors, fixed in 0.8.023. The turn was also held by an agent without an end mark, although its "working" is only a guess from how fresh its log is, and if Claude Code did not continue, the session stayed "working" for good. Now only background agents that Claude Code gives the `finished` mark hold the turn: those started by the Agent tool, which have `toolUseId` in meta.json (workflow agents do not). An agent without the mark also counts as finished when the last record of its log is an answer with `stop_reason: end_turn`. If the turn did wait for agents, they finished, and Claude Code stays silent for a minute, the sweep ends the turn the same way as Stop does: "done" and a notification (the `awaiting` field says when the turn started waiting). The limit of 20 agents pushed out working ones too: now it applies only to finished ones, and all working ones stay. Codex child agents were looked for only from the start of the parent's turn, and a new turn hid an agent working since the previous one: now the search also covers the whole window in which an agent can still count as working. The re-review of 0.8.023 found that the sweep ended a turn that Claude Code had already continued by itself: it does not report the start of its own tool, and while, say, tests ran, a minute without hooks looked like silence — "done" and a notification came. Now the sweep ends a turn only if the session transcript has not changed for a minute either and the last conversation record in it is the end of an answer, not a tool call (0.8.024). Section 16 checks this with a long command of the parent after the agent ended; 0.8.023 fails two checks. The check of 0.8.024 found the rest of the same error: the transcript was checked before taking the lock of the store, and under it only the session record. If Claude Code continued the turn while the sweep waited for the lock, the record did not change (there is no hook for the start of a command), and the stale decision still gave "done" and a notification. Now everything the decision rests on is checked again under the lock: the agents have finished, the transcript has not changed for a minute and ends with the end of an answer (0.8.025). A unit test repeats the race, and on the built binary a script reproduces it by holding the lock and appending to the transcript while `disp ls` waits for it: 0.8.024 gives `done` and a notification, 0.8.025 `working` without a notification.

**Quiet sessions: the process check, build 0.8.004.** The "quiet" status was a guess: the session counts as working, and there have been no events for 30 minutes. A long command (tests in a container), a stuck agent and an agent closed without an end event all looked like that. Now for such a session `disp` looks at the processes (`src/procs.rs`):

- **An agent command is running** — the row stays "● working", and WHAT shows the command and how long it has run: "command 42m: pytest -q". A Claude Code command is a shell started by `claude` itself; its environment has `CLAUDE_CODE_SESSION_ID` and `CLAUDE_PID`. MCP servers get the same variable, but they are not shells. The commands of the Codex 0.169 interface are started not by the session window but by the shared background process `codex app-server`, through its sandbox (`codex-linux-sandbox`, `bwrap`); `CODEX_THREAD_ID` in their environment ties them to the session.
- **No agent process**: "x LOST" marked "agent closed"; `disp ok` removes such a row without `-f`. The hook keeps the process of Claude Code in the `process` field (its number and start time, so another process under the same number is not taken for it) when the `CLAUDE_CODE_SESSION_ID` of the hook matches the session. Codex is alive while a process of its window is in the directory the session works in or in the one Codex was started in (`Session::root`), and in the session's zellij pane by the environment of that process (`ZELLIJ_SESSION_NAME`, `ZELLIJ_PANE_ID`): several panes may run Codex in one directory. This is checked only for sessions in zellij. The window keeps the directory it was started in while the hooks name the one the agent works in: before 0.8.037 an agent reviewing in a fresh clone under `/tmp` was taken for closed.
- **The agent is alive, no commands** — "? stuck"; it counts among "waiting for you" and is highlighted like the rows that need a person.
- **Cannot be checked** (Gemini, Codex in VS Code, records without a process) — "? quiet"; the counter in the header is called "quiet".

The result of the check is kept for 30 seconds: walking `/proc` takes milliseconds, and the panel re-reads the sessions every second. Checked by unit tests on a fake `/proc`, by acceptance section 14 (the agent's process is played by `sleep`) and on live processes: a copy of the real state with the time set 31 minutes ahead showed this Claude Code session as "working · command 31m", the Codex window in zellij as "stuck", and a Codex session without a window as "LOST · agent closed". Where Codex runs commands and what is in their environment was checked on a real Codex 0.169 in a separate zellij session.

Bash version 0.1.0 does not look at processes and fails 10 checks of the acceptance suite: "сводка", "но видна с -a", "молчит" and all seven checks of section 14.

**Labels and answering the agent, version 0.8.0.** The word "accept" meant "result seen, remove the row", and next to a `! WAITING` row it read as answering "yes" to the agent's question. Now the vocabulary is:

- **done** — in the summary, instead of "not accepted": that many `✓ DONE` rows you have not removed yet;
- **remove** (`x` in the panel, `disp ok` on the command line) — result seen, the row leaves the list; such rows are marked `[removed]` in `disp ls -a`;
- **approve** (`a` in the panel) — answer the agent with the default option.

The `accepted` field in the session files stayed as it was — it is the data format — so it means "removed from the list". Bash version 0.1.0 prints the old labels and fails exactly two checks of the acceptance suite: "сводка" and "но видна с -a".

The same from the command line is `disp yes <id>`: it answers exactly one session and refuses if several match the request. Codex was checked with it: while the check ran, a real Codex was waiting for permission in your `dev#3`, and pressing `a` in the shared list next to it would have been risky.

How "approve" works: the panel re-reads the session record, and if the agent still waits, presses Enter in its pane with the command `zellij action write -p terminal_N 13` (`panes::approve` in `src/panes.rs`). Checked live in a separate zellij session on 2026-11-15:

- Claude Code 2.1.325: in the question about permission for a command "1. Yes" was highlighted, `a` in `disp watch` chose it, the command ran, and the row went to "done";
- Codex 0.169: in the question "1. Yes, proceed (y)" was highlighted, and Enter chose it.

Limitations: Enter chooses the default option, and it is not always "yes". For example, the Claude Code question about trusting a directory offers "No, exit" by default, but it is asked at start, before the hooks, and does not show up in the list as "waiting". Your Claude Code settings allow all of `Bash`, so it asks rarely; Codex with its sandbox asks more often.

Along the way an error in the place of Codex sessions was found and fixed. Codex 0.169 runs hooks in its background process `codex app-server`, shared by all sessions; that process has the environment of the pane it was once started from. So for any Codex session the place was recorded as that pane (for you `zellij:dev#3`), and "go to", "approve" and the pane labels would have missed. Now the hook recognises that it was started by the background process (by its ancestors in `/proc`) and takes the place from the environment of the Codex interface process with the same working directory (`under_codex_daemon`, `codex_place` in `src/detect.rs`). If there are several such interfaces in different places and none can be chosen, the place is "?", and "approve" and "go to" refuse rather than press Enter at random.

**The graphical shell, branch `gui`, disp-gui 0.1.0.** An experiment: the same as `disp watch`, but as an ordinary Wayland window in Slint, and in a terminal pane through term-everything from the neighbouring directory `../term-everything`. The dispatcher core is moved into a library (`src/lib.rs`), and the shell is a separate package `gui/` in the same workspace. Its heavy dependencies do not get into `disp`, which the hooks run on every event: `cargo build` at the root still builds only `disp`. The shell is built with `make gui` (about a minute and a half, the program is about 15 MB) and installed with `make install-gui`.

- `disp gui` in a pane of a terminal that reports its size in pixels runs `term-everything --virtual-monitor-size <pane> -- disp-gui`; with the `--window` switch or without a terminal it opens an ordinary window. The paths are set by `DISP_GUI_BIN` and `DISP_TERM_EVERYTHING` and by default taken from `PATH`, and `disp-gui` is also looked for next to `disp`.
- In the window: counters, a list of cards (status as a tile, task, title, agent, place, age), timelines on the right (from a window width of 620 logical pixels), details with the buttons "Approve", "Go to", "Name". The keys are the same as in `disp watch`; a click selects a row, a double click goes to the agent's pane. The logic is shared with the text panel: acceptance, naming, jumping, details, sorting.
- The renderer is software (`renderer-software`): term-everything gives programs no GPU.
- When idle, the window redraws once a minute (a clock without seconds, an age under a minute shown as "<1m"), and with the details open once a second: in a pane every redraw is a whole frame through zellij. Checked by counting frames: in 15 seconds idle, one; with the details, twelve in twelve seconds.

What gets in the way in term-everything 0.7.6 and how to fix it. Three errors were found; the patches for them (`seat-version.patch`, `pixel-order.patch`, `idle-frames.patch`) apply on top of the five existing ones:

- **The mouse does not work** in programs on winit and smithay-client-toolkit, Slint among them. The pointer object gets protocol version 1 instead of the version the program bound `wl_seat` with, so the `wl_pointer.frame` event is never sent, and such programs hold mouse events until it comes. By a protocol trace (`WAYLAND_DEBUG=1`): motions and clicks arrive, `frame` never does. The keyboard works.
- **Red and blue are swapped** for all programs on a host with Wayland: the frame is assembled from `argb8888` buffers (BGRA in memory), and term-everything in Kitty mode takes it for RGBA. Checked with a GTK window with stripes of pure colours. Until the patch is in, `disp gui` sets `TERM_EVERYTHING_PIXEL_TYPE=BGRA8`, but then frames take the slow path through chafa, bypassing the fast one from `kitty-frames.patch`.
- **A third of a core when idle.** A frame of the whole screen is assembled 60 times a second, even when no window has changed and nothing goes to the terminal. Measured: 32–34% of a core for term-everything, with the shell both suspended and running; `disp-gui` itself takes about 1%.

The patches apply to clean sources in order, as in the term-everything README. Built on 2026-11-15 in docker, as described there, and checked in a separate zellij session with a fake terminal:

- colours: a GTK window with stripes of pure colours shows red, green and blue in their places without any hints;
- mouse: hovering highlights a row of the shell, a click selects it, a double click goes to the agent (on a row from vscode, the message "this session is not in zellij");
- idle load with a 1200×740 window: 3.4% of a core instead of 32–34%; about 17 ms of CPU per frame;
- frames take the fast path from `kitty-frames.patch`: compressed, under one id, not stretched by the terminal (header `a=T,i=1,f=32,o=z,…,C=1,q=2`) — both with the hint `TERM_EVERYTHING_PIXEL_TYPE=BGRA8` and without it.

Under the zellij notification frame in the top right corner the picture is not drawn: zellij cuts that area out itself.

**The task by the project the agent works on, version 0.7.0.** An agent started in a shared directory such as `~/projects/tools` is now named after the subdirectory it writes files to (`model_dispatcher`), not after the launch directory (`written_path` and `project_dir` in `src/detect.rs`, the `project` field in the session record). On real Claude Code 2.1.325 and Codex 0.168 it was checked in what form the path comes: `tool_input.file_path` for `Write` and `Edit`, the text of the edit in `tool_input.command` for `apply_patch`. Writes through shell commands (Codex often writes files with a Python script) are not recognised: a command does not tell whether a file was read or written. The repository search, as in git, does not go above `GIT_CEILING_DIRECTORIES`.

**The task by the launch directory, version 0.6.1.** Before, the TASK column was determined by the current directory of the event and changed when the agent moved to another directory: `tui` and `scratchpad` appeared in the list. Now the launch directory is stored in the session (`root`), and the task and the branch are determined by it (`launch_dir` in `src/detect.rs`). A record of the previous version without `root` is fixed at its very first event, without waiting for a prompt, and for quiet sessions when the panel starts or with `disp repair`: the launch directory of a Claude Code session is found from its transcript (`~/.claude/projects/<project>/<id>.jsonl`). Checked on real Claude Code 2.1.325: `CLAUDE_PROJECT_DIR` reaches the hook and does not change after `cd`, while `cwd` in the event data does. Tests: `tests/task_name.rs`.

In version 0.6.2 a long task name is shortened (to no fewer than 12 character cells) before the ID and WHERE columns drop out of the table: the pane number is more useful than the tail of the name.

**Sorting and highlighting, version 0.6.0.** The order by status is changed: needing a person, working, idle, done (`View` in `src/model.rs`); it is shared by `disp ls` and the panel. In the panel the `s` and `S` keys sort the list by agent, task, place and age (`sort_rows` in `src/board.rs`); the place is sorted by the pane number, as a number. Rows that need a person are filled with a background, and a mark on the left shows the selection. Checked by unit tests and in a separate zellij session.

**zellij pane labels, version 0.5.0.** Pane numbers in zellij go in the order of creation, not by position, so a pane cannot be found by eye from the WHERE column (`zellij:dev#4`). With `DISP_PANE_LABEL=1` in the settings the dispatcher puts this number on the pane itself: its name becomes `#4 Session title` (`src/panes.rs`).

- The label is set by the hook through a separate process `zellij action rename-pane`, which it does not wait for: at turn boundaries and when the title has changed. On tool events zellij is not called. When the session closes, the label is taken off (`undo-rename-pane`), and the pane title goes back to what the program sets.
- `disp label` labels the panes of all open sessions at once; for a session without a title it takes one from the pane title. `disp unlabel` takes the dispatcher's labels off all panes.
- The pane name replaces the title the program sets, in `zellij action list-panes` too. So the title of a Codex session is now taken from its list of sessions `~/.codex/session_index.jsonl` (the `thread_name` field), and the pane title is a fallback source; a dispatcher label is not taken for a title from the agent.
- Only panes with sessions of agents the dispatcher knows about are labelled. A session started before the hooks were connected appears after the agent restarts.

Checked: unit tests, tests with a fake zellij (`tests/pane_labels.rs`) and live in the `dev` session — with `disp label` and with hook events fed by hand with a separate state directory: a prompt put a label on the pane, and closing the session brought the program's title back. A label change on the events of a real agent has not been seen yet.

**Stage 3 (the timeline) is done, version 0.4.0.** The `t` key in the panel replaces the WHAT column with a timeline for each session; `+` and `-` change the window from 30 minutes to a day. The timeline is built from `events.jsonl` (`src/timeline.rs`). The height of the bar shows importance: waiting for a person and a failure are the highest (yellow, red), work is medium (light blue), silence is the same in lilac, a done and not accepted result is a narrow green bar, idle a thin grey line. For an accepted session the timeline breaks off at the moment of acceptance.

The timeline is drawn in two ways (`src/tui/gfx.rs`, `src/tui/view.rs`):

- **As pictures** with the Kitty graphics protocol, as in term-gfx: each row gets a picture of its own, RGBA with a transparent background, as wide as the timeline and one character cell high. At start the panel asks the terminal whether it knows the protocol and takes the size of a character cell in pixels. A picture is sent again only when it has changed; the window shifts by whole pixels, so with a three-hour window that is once every half minute.
- **As characters** (`━` and `─` in the colour of the status) if the terminal does not know the protocol or does not report its size in pixels. `DISP_GFX=0` in the settings forces this mode, `DISP_GFX=1` forces pictures without asking the terminal.

How this was checked. I cannot see the screen, so a fake terminal was built (`dev/faketerm.py`): a zellij client in a pseudo-terminal that answers requests like a terminal with the protocol and writes everything zellij sends it to a file; `dev/shots.py` builds a PNG from that log with the pictures in their places. This way it was checked in a separate zellij 0.46 session: zellij decodes the pictures itself and places them anew, clipping them at the pane borders and around floating panes; transparency is kept; text and line erasure over a picture do not remove it; a picture with the same id replaces the earlier one; on leaving the panel and on turning the timeline off the pictures are deleted. The timelines stand on the rows of their sessions in the table and in the cards, and on the real state they match the log. Not checked: how it looks in Ghostty — colours on a transparent background, whether pictures flicker when replaced, whether the timeline lines up evenly with the text.

**Stage 2 (the panel) is done, version 0.3.0.** `disp watch` is a panel on ratatui: row selection, details, acceptance with a confirmation for working sessions, naming, the log, a jump to the agent's pane (`zellij action focus-pane-id terminal_N`). The keys are in the "Panel and notifications" section. The panel code is in `src/tui/`, and the selection and acceptance rules it shares with the commands are in `src/board.rs`. Checked by unit tests (rendering to memory at widths of 50, 60, 80 and 110 columns, key parsing) and live in a separate zellij session on a test state: the table (140 columns) and the cards (50 columns), all actions from the key table, updates when files change, exit on `q` and on SIGTERM with the terminal restored. Not checked: the `g` jump to a pane on another tab, and how the panel looks next to real agents — that is visible only on a live screen. Build, test and install: `make`, `make test`, `make install` (installs into `~/.local/bin/disp` by renaming, so the hooks are not interrupted). Next: stage 3, graphics.

The idea fits this scheme without rework: the panel is a second reader of the same files, and the hooks need no changes.

The data contract the panel can rely on:

- `~/.local/state/disp/sessions/<agent>-<session_id>.json` — one JSON line per session. Fields: `agent`, `session_id`, `cwd` (the current directory), `root` (the launch directory), `project` (the project directory, if it is deeper than the launch directory), `task`, `branch`, `where`, `status` (`idle`, `working`, `waiting`, `done`, `error`), `detail`, `title`, `tsrc` (where the title comes from: `agent` — from the agent itself, `name` — set with `disp name`, no field — from the first prompt), `last_prompt`, `last_reply`, `started`, `updated`, `turn_started`, `done_at`, `ended`, `end_reason`, `accepted`, `subtasks` (`{id: {s: text, d: done}}`), `subagents`, `bg`. Times are unix seconds.
- `events.jsonl` — the log of status changes: `ts`, `agent`, `sid`, `task`, `where`, `from`, `to`.
- `disp ls --json` — the same plus the computed `sid` (short id) and `view` (`wait`, `err`, `lost`, `done`, `quiet`, `work`, `idle`).
- Writes are atomic (a temporary file and rename), so the files can be read at any moment. Five times a second the panel compares the names, modification times and sizes of the files in the sessions directory and re-reads them only when they change; a separate inotify subscription was not needed.
- The panel performs actions with the same code as `disp ok` and `disp name`: under the shared lock it re-reads the session file and writes to it.

What to draw in pixels and what to leave as text:

- **As text** (ratatui): the table itself. Task names and statuses must be readable at any pane size.
- **In pixels** (with the same protocol as in term-gfx): a timeline for each session over the last hours from `events.jsonl` — coloured segments "working / waiting / done". It shows at once who has spent how long waiting for you. Also rings of subtask progress and pulsing of waiting rows.
- **A fallback mode** in pseudo-graphics (blocks, Braille) when the graphics protocol is not available.

The timeline and the fallback mode are done (stage 3, above). Subtask rings and pulsing of waiting rows are not.

Redraw only when files change: 131 frames a second are not needed here.

This is worth doing on your machine, next to term-gfx: graphics in a zellij pane have to be seen by eye, and I cannot check them from the cloud.

### Other

- `disp go <id>` — a jump to the session's pane from the command line. In the panel the `g` key already does this (`zellij action focus-pane-id terminal_N`); it remains to move it into a separate command.
- Codex subtasks: look in `payloads.tsv` whether PostToolUse comes for a plan update.
- A task registry on top of sessions (Backlog.md) — when work outside agents needs to be seen.

## Sources

- [Claude Code: hooks reference](https://code.claude.com/docs/en/hooks.md)
- [Gemini CLI: hooks reference](https://geminicli.com/docs/hooks/reference/)
- [Codex CLI: hooks after GA (third-party review)](https://codex.danielvaughan.com/2026/05/25/codex-cli-hooks-after-ga-event-model-trust-verification-production-patterns/)
- [Codex: the official hooks page](https://developers.openai.com/codex/hooks) (redirects to [learn.chatgpt.com/docs/hooks](https://learn.chatgpt.com/docs/hooks))

## Appendix A. The `disp` script

```bash title="disp"
#!/usr/bin/env bash
# disp — a session dispatcher for AI agents (Claude Code, Codex CLI, Gemini CLI).
#
# Agent hooks call `disp hook <agent>`; the script keeps one JSON file per
# session and shows a common table: what is working, what is waiting for you,
# what is done and not accepted yet.
#
# Required: bash 4+, jq. Recommended: flock, git, notify-send, curl.
# State:     ${XDG_STATE_HOME:-~/.local/state}/disp/
# Settings:  ${XDG_CONFIG_HOME:-~/.config}/disp/env   (KEY=VALUE lines)

set -u
VERSION="0.1.0"
STATE_DIR="${DISP_STATE_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/disp}"
SESS_DIR="$STATE_DIR/sessions"
CONF_FILE="${DISP_CONFIG:-${XDG_CONFIG_HOME:-$HOME/.config}/disp/env}"

now_ts() { printf '%s' "${DISP_NOW:-$(date +%s)}"; }

# Only known keys are read; the file is not run as shell code.
load_conf() {
  [ -r "$CONF_FILE" ] || return 0
  local k v
  while IFS='=' read -r k v || [ -n "$k" ]; do
    k="${k#"${k%%[![:space:]]*}"}"
    k="${k%"${k##*[![:space:]]}"}"
    case "$k" in '' | '#'*) continue ;; esac
    k="${k#export }"
    v="${v%$'\r'}"
    v="${v#\"}"; v="${v%\"}"
    v="${v#\'}"; v="${v%\'}"
    case "$k" in
      DISP_TG_TOKEN | DISP_TG_CHAT | DISP_NOTIFY_CMD | DISP_NOTIFY_MIN_SEC | DISP_DESKTOP | \
        DISP_AUTO_OK_ON_EXIT | DISP_STALE_MIN | DISP_DEBUG | DISP_PANE_TITLE)
        [ -n "${!k:-}" ] || printf -v "$k" '%s' "$v"
        ;;
    esac
  done <"$CONF_FILE"
}

# ---------------------------------------------------------------- hook ------

detect_where() {
  if [ -n "${ZELLIJ:-}" ] || [ -n "${ZELLIJ_SESSION_NAME:-}" ]; then
    printf 'zellij:%s#%s' "${ZELLIJ_SESSION_NAME:-?}" "${ZELLIJ_PANE_ID:-?}"
  elif [ -n "${TMUX:-}" ]; then
    printf 'tmux:%s' "${TMUX_PANE:-?}"
  elif [ "${TERM_PROGRAM:-}" = vscode ] ||
    [ -n "${VSCODE_PID:-}${VSCODE_IPC_HOOK:-}${VSCODE_IPC_HOOK_CLI:-}${VSCODE_CWD:-}" ]; then
    printf 'vscode'
  elif [ -n "${TERM_PROGRAM:-}" ]; then
    printf '%s' "$TERM_PROGRAM"
  elif [ -n "${GHOSTTY_RESOURCES_DIR:-}" ]; then
    printf 'ghostty'
  else
    printf 'tty'
  fi
}

# A short session name that the agent made up itself. Claude Code writes it to the transcript
# (ai-title records, custom-title after /rename). For the other agents we take the title of
# the zellij pane: Codex puts "topic | project" there.
agent_title() { # agent_title <agent> <transcript_path> <full|fast> <directory name>
  local agent="$1" tp="$2" mode="$3" dir="${4:-}" t="" id kind rest
  if [ "$agent" = claude ]; then
    [ -n "$tp" ] && [ -r "$tp" ] || return 0
    tail -c 4000000 -- "$tp" 2>/dev/null | grep -a -E '"type":"(ai-title|custom-title)"' |
      jq -rRn '[inputs | fromjson?]
        | ((map(select(.type == "custom-title")) | last | .customTitle)
           // (map(select(.type == "ai-title")) | last | .aiTitle) // empty)' 2>/dev/null
    return 0
  fi
  [ "$mode" = full ] && [ "${DISP_PANE_TITLE:-1}" != 0 ] && [ -n "${ZELLIJ_PANE_ID:-}" ] &&
    command -v zellij >/dev/null 2>&1 || return 0
  local zl=(zellij action list-panes)
  command -v timeout >/dev/null 2>&1 && zl=(timeout 2 "${zl[@]}")
  while read -r id kind rest; do
    [ "$id" = "terminal_${ZELLIJ_PANE_ID}" ] && t="$rest" && break
  done < <("${zl[@]}" 2>/dev/null)
  [ -n "$t" ] || return 0
  # Strip the spinner at the start and " | project" at the end; the shell title
  # (user@host:path), the agent name and the directory name do not count as a task name.
  printf '%s' "$t" | jq -rR --arg agent "$agent" --arg dir "$dir" '
    sub("^[^\\p{L}\\p{N}]+"; "")
    | (if $dir != "" and endswith(" | " + $dir) then .[0:(length - (" | " + $dir | length))] else . end)
    | sub("\\s+$"; "")
    | if . == "" or . == $dir or (ascii_downcase == ($agent | ascii_downcase))
         or test("^\\S+@\\S+:\\S*$") then empty else . end' 2>/dev/null
}

send_note() {
  local text title
  text="$(jq -r '.text // ""' <<<"$1" 2>/dev/null)"
  title="$(jq -r '.title // ""' <<<"$1" 2>/dev/null)"
  [ -n "$text" ] || return 0
  if [ -n "${DISP_NOTIFY_CMD:-}" ]; then
    ("$DISP_NOTIFY_CMD" "$text" "$title" </dev/null >/dev/null 2>&1 &)
  fi
  if [ "${DISP_DESKTOP:-1}" != 0 ] && command -v notify-send >/dev/null 2>&1; then
    (notify-send -a disp -- "$text" "$title" </dev/null >/dev/null 2>&1 &)
  fi
  # Only the status line goes to Telegram: the task name, the agent, the place. No prompt text.
  if [ -n "${DISP_TG_TOKEN:-}" ] && [ -n "${DISP_TG_CHAT:-}" ] && command -v curl >/dev/null 2>&1; then
    (printf 'url = "https://api.telegram.org/bot%s/sendMessage"\n' "$DISP_TG_TOKEN" |
      curl -sS --max-time 8 -o /dev/null -K - \
        --data-urlencode "chat_id=${DISP_TG_CHAT}" \
        --data-urlencode "text=${text}" >/dev/null 2>&1 &)
  fi
}

# A state transition. stdin: the hook payload. Output, three JSON lines:
# the new state, the notification (or null), the log entry (or null).
read -r -d '' JQ_STEP <<'JQ' || true
def oneline: tostring | gsub("[\\n\\r\\t]+"; " ") | gsub("^ +| +$"; "");
def clip($n): if length > $n then .[0:$n - 1] + "…" else . end;
def dur($d): if $d < 60 then "\($d)с" elif $d < 3600 then "\($d / 60 | floor)м"
             else "\($d / 3600 | floor)ч \(($d % 3600) / 60 | floor)м" end;
(if type == "object" then . else {} end) as $p
| ($oldf[0] // {}) as $o
| ($o + {
    agent: $agent,
    session_id: $sid,
    cwd: (if $cwd != "" then $cwd else ($o.cwd // "") end),
    task: (if $task != "" then $task else ($o.task // "") end),
    branch: (if $fresh == "1" then $branch else ($o.branch // "") end),
    where: $where,
    started: ($o.started // $now),
    updated: $now,
    status: ($o.status // "idle"),
    title: ($o.title // ""),
    detail: ($o.detail // ""),
    ended: false,
    accepted: ($o.accepted // false),
    subtasks: ($o.subtasks // {}),
    subagents: ($o.subagents // 0),
    bg: ($o.bg // 0)
  }) as $s
| (if $s.branch != "" and $s.branch != $s.task and $s.branch != "main" and $s.branch != "master"
   then $s.task + "@" + $s.branch else $s.task end) as $label
| ({claude: "Claude", codex: "Codex", gemini: "Gemini"}[$agent] // $agent) as $who
| (if $act == "start" then
     $s
   elif $act == "prompt" then
     $s + {
       status: "working", turn_started: $now, accepted: false, detail: "", bg: 0,
       title: (if ($p.session_title // "") != "" then ($p.session_title | oneline | clip(80))
               elif $s.title != "" then $s.title
               else (($p.prompt // "") | oneline | clip(80)) end),
       last_prompt: (($p.prompt // "") | oneline | clip(300))
     }
   elif $act == "tool" then
     $s + (if $s.status == "waiting" or $s.status == "idle" or $s.status == "error"
              or ($s.status == "done" and $p.agent_id == null)
           then {status: "working", detail: ""} else {} end)
   elif $act == "ask" then
     ("разрешение: " + (($p.tool_name // "?") | oneline | clip(40))) as $d
     | $s + {status: "waiting", detail: $d, accepted: false}
       + (if $s.status != "waiting"
          then {_n: {text: "✋ \($label) · \($who) ждёт тебя · \($d) · \($where)", title: $s.title}}
          else {} end)
   elif $act == "note" then
     (($p.notification_type // "") | tostring) as $nt
     | (($p.message // $nt) | oneline | clip(80)) as $d
     | if ($nt | test("^(permission_prompt|elicitation_dialog|elicitation_url_dialog|agent_needs_input|toolpermission)$"; "i"))
          or ($nt == "" and $s.status == "working") then
         $s + {status: "waiting", accepted: false}
         + (if $s.status != "waiting"
            then {detail: $d, _n: {text: "✋ \($label) · \($who) ждёт тебя · \($d) · \($where)", title: $s.title}}
            else {} end)
       elif $nt == "idle_prompt" and $s.status == "working" then
         $s + {status: "done", done_at: $now, detail: "", accepted: false}
       else $s end
   elif $act == "tnew" then
     if $p.task_id == null then $s
     else $s + {subtasks: ($s.subtasks + {($p.task_id | tostring):
            {s: (($p.task_subject // "") | oneline | clip(80)), d: false}})} end
   elif $act == "tdone" then
     if $p.task_id == null then $s
     else ($p.task_id | tostring) as $id
       | $s + {subtasks: ($s.subtasks + {($id):
            {s: (($s.subtasks[$id].s // $p.task_subject // "") | oneline | clip(80)), d: true}})} end
   elif $act == "subup" then
     $s + {subagents: ($s.subagents + 1)}
   elif $act == "subdown" then
     $s + {subagents: ([$s.subagents - 1, 0] | max)}
   elif $act == "stop" then
     ($now - ($s.turn_started // $now)) as $d
     | ($p.background_tasks | if type == "array" then length elif type == "number" then . else 0 end) as $bg
     | $s + {
         status: "done", done_at: $now, detail: "", bg: $bg, subagents: 0, accepted: false,
         last_reply: (($p.last_assistant_message // $p.prompt_response // "") | oneline | clip(300)
                      | if . == "" then ($s.last_reply // "") else . end)
       }
       + (if $d >= $minsec
          then {_n: {text: ("✅ \($label) · \($who) закончил ход (\(dur($d)))"
                            + (if $bg > 0 then " · в фоне: \($bg)" else "" end) + " · \($where)"),
                     title: $s.title}}
          else {} end)
   elif $act == "fail" then
     (($p.error // $p.message // $p.reason // "сбой") | oneline | clip(80)) as $d
     | $s + {status: "error", done_at: $now, detail: $d, accepted: false,
             _n: {text: "⛔ \($label) · \($who): \($d) · \($where)", title: $s.title}}
   elif $act == "intr" then
     # The user interrupted the turn (Codex: Interrupt). They are at the keyboard, so no
     # notification is needed, but the row stays in the list until it is accepted explicitly.
     $s + (if $s.status == "working" or $s.status == "waiting"
           then {status: "done", done_at: $now, detail: "ход прерван", subagents: 0, accepted: false}
           else {} end)
   elif $act == "end" then
     (($p.reason // "") | tostring) as $r
     | $s + {ended: true, end_reason: $r}
       + (if $autook == "1" and $s.status == "done" and ($r | test("^(prompt_input_exit|logout|exit)$"))
          then {accepted: true, accepted_at: $now} else {} end)
   else $s end) as $r
| (if $atitle == "" or ($r.tsrc // "") == "name" then $r
   else $r + {title: ($atitle | oneline | clip(80)), tsrc: "agent"} end) as $r
| ($r | del(._n)),
  ($r._n // null),
  (if ($o.status // "new") != $r.status or $act == "end"
   then {ts: $now, agent: $agent, sid: $sid, task: $label, where: $where,
         from: ($o.status // "new"), to: (if $act == "end" then "ended" else $r.status end)}
   else null end)
JQ

hook_main() {
  local agent="$1" ev_arg="$2" payload="$3"
  command -v jq >/dev/null 2>&1 || {
    echo "$(date '+%F %T') disp: jq не найден"
    return 0
  }
  [ -n "$payload" ] || payload='{}'
  load_conf

  if [ "${DISP_DEBUG:-0}" = 1 ]; then
    (
      umask 077
      printf '%s\t%s\t%s\n' "$(date '+%F %T')" "$agent" \
        "$(printf '%s' "$payload" | jq -c . 2>/dev/null || printf '"<не JSON>"')" \
        >>"$STATE_DIR/payloads.tsv"
    )
  fi

  local sid="" ev="" cwd="" tp=""
  IFS=$'\x1f' read -r sid ev cwd tp < <(
    printf '%s' "$payload" | jq -r --arg ev "$ev_arg" '
      (if type == "object" then . else {} end)
      | [(.session_id // .sessionId // .thread_id // .conversation_id // "" | tostring),
         (.hook_event_name // $ev | tostring),
         (.cwd // "" | tostring),
         (.transcript_path // "" | tostring)] | join("\u001f")' 2>/dev/null
  ) || true
  [ -n "$ev" ] || ev="$ev_arg"
  sid="$(printf '%s' "$sid" | tr -cd 'A-Za-z0-9._-' | cut -c1-80)"
  [ -n "$sid" ] || sid="nosid-${PPID:-0}"
  [ -n "$cwd" ] || cwd="$PWD"

  local act
  case "$ev" in
    SessionStart) act=start ;;
    UserPromptSubmit | BeforeAgent) act=prompt ;;
    PostToolUse | PostToolUseFailure | PostToolBatch | AfterTool) act=tool ;;
    PermissionRequest) act=ask ;;
    Notification) act=note ;;
    TaskCreated) act=tnew ;;
    TaskCompleted) act=tdone ;;
    SubagentStart) act=subup ;;
    SubagentStop) act=subdown ;;
    Stop | AfterAgent) act=stop ;;
    StopFailure) act=fail ;;
    Interrupt) act=intr ;;
    SessionEnd) act=end ;;
    *) return 0 ;;
  esac

  local file="$SESS_DIR/${agent}-${sid}.json" task="" branch="" fresh=0
  if [ ! -s "$file" ] || [ "$act" = start ] || [ "$act" = prompt ]; then
    fresh=1
    if [ -n "${DISP_TASK:-}" ]; then
      task="$DISP_TASK"
    else
      local top=""
      top="$(git -C "$cwd" rev-parse --show-toplevel 2>/dev/null)" || top=""
      task="$(basename -- "${top:-$cwd}")"
    fi
    branch="$(git -C "$cwd" symbolic-ref --quiet --short HEAD 2>/dev/null)" || branch=""
  fi

  local where now
  where="$(detect_where)"
  now="$(now_ts)"

  # The name the agent gave the session itself. Tool events are the most frequent, so on them
  # we look for the name only while it is not found yet and the row has not been named by hand.
  local atitle="" cur=""
  if [ "$act" = tool ]; then
    [ -s "$file" ] && cur="$(<"$file")"
    case "$cur" in
      *'"tsrc":"agent"'* | *'"tsrc":"name"'*) ;;
      *) atitle="$(agent_title "$agent" "$tp" fast "${cwd##*/}")" ;;
    esac
  else
    atitle="$(agent_title "$agent" "$tp" full "${cwd##*/}")"
  fi

  if command -v flock >/dev/null 2>&1; then
    exec 9>"$STATE_DIR/lock"
    flock -w 3 9 || true
  fi

  local oldsrc="$file" out=""
  [ -s "$file" ] || oldsrc=/dev/null
  step() {
    printf '%s' "$payload" | jq -c \
      --slurpfile oldf "$1" \
      --arg agent "$agent" --arg sid "$sid" --arg act "$act" --arg cwd "$cwd" \
      --arg task "$task" --arg branch "$branch" --arg fresh "$fresh" --arg where "$where" \
      --arg autook "${DISP_AUTO_OK_ON_EXIT:-0}" --arg atitle "$atitle" \
      --argjson now "$now" --argjson minsec "${DISP_NOTIFY_MIN_SEC:-120}" \
      "$JQ_STEP" 2>/dev/null
  }
  out="$(step "$oldsrc")" || out=""
  # A broken state file or a broken payload: start the row over from an empty payload.
  [ -n "$out" ] || out="$(payload='{}' step /dev/null)" || out=""
  [ -n "$out" ] || {
    echo "$(date '+%F %T') disp: не удалось обработать событие $ev ($agent/$sid)"
    return 0
  }

  local state="" note="" event=""
  {
    IFS= read -r state
    IFS= read -r note || true
    IFS= read -r event || true
  } <<<"$out"
  [ -n "$state" ] || return 0
  (
    umask 077
    printf '%s\n' "$state" >"$file.tmp.$$" && mv -f "$file.tmp.$$" "$file"
    case "$event" in '{'*) printf '%s\n' "$event" >>"$STATE_DIR/events.jsonl" ;; esac
  )
  exec 9>&- 2>/dev/null || true
  case "$note" in '{'*) send_note "$note" ;; esac
  return 0
}

cmd_hook() {
  local agent="${1:-unknown}" ev_arg="${2:-}" payload=""
  (umask 077; mkdir -p "$SESS_DIR") 2>/dev/null
  payload="$(cat 2>/dev/null)" || payload=""
  # Whatever happens inside, return 0 to the agent and print nothing
  # (Gemini CLI expects JSON on stdout, so it gets an empty object).
  (hook_main "$agent" "$ev_arg" "$payload") >>"$STATE_DIR/hook.log" 2>&1
  [ "$agent" = gemini ] && printf '{}\n'
  exit 0
}

# ---------------------------------------------------------------- output ----

need_jq() {
  command -v jq >/dev/null 2>&1 || {
    echo "disp: нужен jq (sudo apt install jq)" >&2
    exit 1
  }
}

all_states() {
  shopt -s nullglob
  local files=("$SESS_DIR"/*.json)
  shopt -u nullglob
  [ "${#files[@]}" -gt 0 ] || return 0
  cat -- "${files[@]}" 2>/dev/null
}

read -r -d '' JQ_LIB <<'JQ' || true
def short: (.session_id | tostring | gsub("[^A-Za-z0-9]"; "") | ascii_downcase | .[-6:]);
def view:
  if .status == "waiting" then "wait"
  elif .status == "error" then "err"
  elif .status == "done" then "done"
  elif .status == "working" and .ended then "lost"
  elif .status == "working" and ($now - .updated) > ($stale * 60) then "quiet"
  elif .status == "working" then "work"
  else "idle" end;
def rows: [inputs | fromjson? // empty | select(type == "object" and .session_id != null)
           | . + {sid: short} | . + {view: view}];
def tlabel: if (.branch // "") != "" and .branch != .task and .branch != "main" and .branch != "master"
           then .task + "@" + .branch else (.task // "") end;
JQ

read -r -d '' JQ_LS <<'JQ' || true
def pad($n): if length >= $n then .[0:$n] else . + (" " * ($n - length)) end;
def clip($n): if $n <= 0 then "" elif length > $n then .[0:$n - 1] + "…" else . end;
def age($t): ($now - $t) as $d
  | if $d < 60 then "\($d)с" elif $d < 3600 then "\($d / 60 | floor)м"
    elif $d < 86400 then "\($d / 3600 | floor)ч" else "\($d / 86400 | floor)д" end;
def paint($c): if $color == "1" then "\u001b[" + $c + "m" + . + "\u001b[0m" else . end;
{wait: 0, err: 1, lost: 2, done: 3, quiet: 4, work: 5, idle: 6} as $ord
| {wait: "! ЖДЁТ", err: "x СБОЙ", lost: "x ПРЕРВАНА", done: "✓ ГОТОВО",
   quiet: "? тихо", work: "● работает", idle: "○ простой"} as $name
| {wait: "1;33", err: "1;31", lost: "1;31", done: "32", quiet: "35", work: "36", idle: "2"} as $col
| rows
| (if $all == "1" then .
   else map(select((.accepted | not)
                   and ((.view == "idle" and (.ended or ($now - .updated) > 43200)) | not))) end)
| sort_by([$ord[.view], .updated])
| . as $r
| ([$cols - 81, 12] | max) as $tw
| if ($r | length) == 0 then
    "Незакрытых сессий нет.  (disp ls -a покажет и принятые)"
  else
    ("ждут тебя: \($r | map(select(.view == "wait" or .view == "err" or .view == "lost")) | length)"
     + " · не принято: \($r | map(select(.view == "done")) | length)"
     + " · работают: \($r | map(select(.view == "work")) | length)"
     + " · тихо: \($r | map(select(.view == "quiet")) | length)"),
    (("ID" | pad(6)) + " " + ("СТАТУС" | pad(10)) + " " + ("АГЕНТ" | pad(6)) + " "
     + ("ЗАДАЧА" | pad(22)) + " " + ("ПОДЗ" | pad(7)) + " " + ("ГДЕ" | pad(18)) + " "
     + ("ВОЗР" | pad(4)) + " ЧТО" | paint("1")),
    ($r[]
     | .view as $v
     | (.subtasks // {} | to_entries) as $st
     | ((if ($st | length) > 0 then "\($st | map(select(.value.d)) | length)/\($st | length)" else "—" end)
        + (if (.subagents // 0) > 0 then " а\(.subagents)" else "" end)
        + (if (.bg // 0) > 0 then " ф\(.bg)" else "" end)) as $sub
     | ((if (.detail // "") != "" then .detail + " · " else "" end) + (.title // "")) as $what
     | ((.sid | pad(6)) + " " + ($name[.view] | pad(10)) + " " + ((.agent // "?") | pad(6)) + " "
        + (tlabel | clip(22) | pad(22)) + " " + ($sub | clip(7) | pad(7)) + " "
        + ((if .ended then "закрыта" else (.where // "?") end) | clip(18) | pad(18)) + " "
        + (age(.updated) | pad(4)) + " " + ($what | clip($tw))
        + (if .accepted then "  [принято]" else "" end))
       | paint($col[$v]))
  end
JQ

read -r -d '' JQ_SHOW <<'JQ' || true
def t($x): if $x == null then "—" else ($x | strftime("%Y-%m-%d %H:%M:%S UTC")) end;
rows | map(select(.sid == $q or (.sid | startswith($q)) or .task == $q or .session_id == $q))
| if length == 0 then "Не найдено: \($q)"
  else .[]
    | "\(.sid)  \(tlabel)  [\(.agent)]",
      "  статус:    \(.status)\(if .ended then " (сессия закрыта\(if (.end_reason // "") != "" then ": " + .end_reason else "" end))" else "" end)\(if .accepted then " [принято]" else "" end)",
      (if (.detail // "") != "" then "  деталь:    \(.detail)" else empty end),
      "  что:       \(.title // "")",
      (if (.last_prompt // "") != "" and .last_prompt != .title then "  промпт:    \(.last_prompt)" else empty end),
      (if (.last_reply // "") != "" then "  ответ:     \(.last_reply)" else empty end),
      "  где:       \(.where // "?")",
      "  каталог:   \(.cwd // "")",
      "  сессия:    \(.session_id)",
      "  начата:    \(t(.started))",
      "  обновлена: \(t(.updated))",
      (if (.done_at // null) != null then "  ход окончен: \(t(.done_at))" else empty end),
      (if (.subagents // 0) > 0 then "  субагентов в работе: \(.subagents)" else empty end),
      (if (.bg // 0) > 0 then "  фоновых задач на момент остановки: \(.bg)" else empty end),
      ((.subtasks // {}) | to_entries
       | if length > 0 then "  подзадачи:", (.[] | "    [\(if .value.d then "x" else " " end)] \(.value.s)") else empty end),
      ""
  end
JQ

term_cols() {
  local c="${COLUMNS:-}"
  [ -n "$c" ] || c="$(tput cols 2>/dev/null)" || c=""
  case "$c" in '' | *[!0-9]*) c=120 ;; esac
  printf '%s' "$c"
}

cmd_ls() {
  need_jq
  load_conf
  local all=0 color=0
  [ -t 1 ] && color=1
  [ "${DISP_COLOR:-}" = 1 ] && color=1
  [ "${DISP_COLOR:-}" = 0 ] && color=0
  while [ $# -gt 0 ]; do
    case "$1" in
      -a | --all) all=1 ;;
      --json)
        all_states | jq -Rn --argjson now "$(now_ts)" --argjson stale "${DISP_STALE_MIN:-30}" \
          "$JQ_LIB rows"
        return
        ;;
    esac
    shift
  done
  all_states | jq -Rrn --argjson now "$(now_ts)" --argjson stale "${DISP_STALE_MIN:-30}" \
    --argjson cols "$(term_cols)" --arg all "$all" --arg color "$color" "$JQ_LIB $JQ_LS"
}

cmd_show() {
  need_jq
  load_conf
  [ $# -ge 1 ] || {
    echo "использование: disp show <id|задача>" >&2
    exit 2
  }
  all_states | jq -Rrn --argjson now "$(now_ts)" --argjson stale "${DISP_STALE_MIN:-30}" \
    --arg q "$1" "$JQ_LIB $JQ_SHOW"
}

# The list of session files that match the selector.
match_files() {
  local q="$1" f
  shopt -s nullglob
  for f in "$SESS_DIR"/*.json; do
    jq -e --arg q "$q" --argjson now "$(now_ts)" --argjson stale "${DISP_STALE_MIN:-30}" '
      def short: (.session_id | tostring | gsub("[^A-Za-z0-9]"; "") | ascii_downcase | .[-6:]);
      select(type == "object" and .session_id != null)
      | if $q == "--ended" then (.ended == true and (.accepted | not))
        elif $q == "--done" then (.status == "done" and (.accepted | not))
        else (short == $q or (($q | length) >= 3 and (short | startswith($q))) or .task == $q or .session_id == $q) end
    ' "$f" >/dev/null 2>&1 && printf '%s\n' "$f"
  done
  shopt -u nullglob
}

edit_file() { # edit_file <file> <jq-filter> [extra jq arguments]
  local f="$1" filter="$2"
  shift 2
  local new
  new="$(jq -c "$@" "$filter" "$f" 2>/dev/null)" || return 1
  [ -n "$new" ] || return 1
  (
    umask 077
    printf '%s\n' "$new" >"$f.tmp.$$" && mv -f "$f.tmp.$$" "$f"
  )
}

cmd_ok() {
  need_jq
  load_conf
  [ $# -ge 1 ] || {
    echo "использование: disp ok [-f] <id|задача>... | --ended | --done" >&2
    exit 2
  }
  local q f n=0 skipped=0 force=0
  for q in "$@"; do
    case "$q" in -f | --force) force=1 ;; esac
  done
  for q in "$@"; do
    case "$q" in -f | --force) continue ;; esac
    while IFS= read -r f; do
      [ -n "$f" ] || continue
      # An active session cannot be accepted: it would leave the list while it is still working
      # or waiting for you.
      if [ "$force" = 0 ] && jq -e '(.status == "working" or .status == "waiting") and (.ended != true)' "$f" >/dev/null 2>&1; then
        skipped=$((skipped + 1))
        jq -r '"пропущено (ещё \(if .status == "waiting" then "ждёт тебя" else "работает" end)): \(.task // "?") [\(.agent // "?")] \(.title // "")"' "$f" >&2
        continue
      fi
      if edit_file "$f" '.accepted = true | .accepted_at = $now' --argjson now "$(now_ts)"; then
        n=$((n + 1))
        jq -r '"принято: \(.task // "?") [\(.agent // "?")] \(.title // "")"' "$f"
      fi
    done < <(match_files "$q")
  done
  [ "$skipped" -eq 0 ] || echo "Активные сессии не приняты. Если сессия мертва: disp ok -f <id>" >&2
  [ "$n" -gt 0 ] || {
    [ "$skipped" -gt 0 ] || echo "Ничего не найдено под: $*" >&2
    exit 1
  }
}

cmd_name() {
  need_jq
  [ $# -ge 2 ] || {
    echo "использование: disp name <id> <текст>" >&2
    exit 2
  }
  local q="$1" f n=0
  shift
  local text="$*"
  while IFS= read -r f; do
    [ -n "$f" ] || continue
    edit_file "$f" '.title = $t | .tsrc = "name"' --arg t "$text" && n=$((n + 1))
  done < <(match_files "$q")
  [ "$n" -gt 0 ] || {
    echo "Не найдено: $q" >&2
    exit 1
  }
}

cmd_log() {
  need_jq
  local n="${1:-30}"
  case "$n" in '' | *[!0-9]*) n=30 ;; esac
  [ -s "$STATE_DIR/events.jsonl" ] || {
    echo "Журнал пуст."
    return 0
  }
  tail -n "$n" "$STATE_DIR/events.jsonl" | jq -Rr '
    fromjson? // empty
    | {new: "новая", idle: "простой", working: "работает", waiting: "ЖДЁТ", done: "ГОТОВО",
       error: "СБОЙ", ended: "закрыта"} as $n
    | "\(.ts | localtime | strftime("%m-%d %H:%M"))  \(.agent)  \(.task)  \($n[.from] // .from) → \($n[.to] // .to)  (\(.where))"'
}

cmd_gc() {
  need_jq
  local days="${1:-7}" f n=0
  case "$days" in '' | *[!0-9]*) days=7 ;; esac
  shopt -s nullglob
  for f in "$SESS_DIR"/*.json; do
    if jq -e --argjson now "$(now_ts)" --argjson d "$days" '
        (.accepted == true or ((.status // "idle") == "idle"))
        and ($now - (.updated // 0)) > ($d * 86400)' "$f" >/dev/null 2>&1; then
      rm -f -- "$f" && n=$((n + 1))
    fi
  done
  shopt -u nullglob
  if [ -s "$STATE_DIR/events.jsonl" ] && [ "$(wc -l <"$STATE_DIR/events.jsonl")" -gt 5000 ]; then
    tail -n 5000 "$STATE_DIR/events.jsonl" >"$STATE_DIR/events.jsonl.tmp.$$" &&
      mv -f "$STATE_DIR/events.jsonl.tmp.$$" "$STATE_DIR/events.jsonl"
  fi
  echo "удалено записей: $n (принятые и пустые старше $days дн.)"
}

cmd_watch() {
  local sec="${1:-2}" out
  trap 'printf "\033[?25h"; exit 0' INT TERM
  printf '\033[?25l'
  while :; do
    out="$(DISP_COLOR=1 COLUMNS="$(term_cols)" cmd_ls)"
    printf '\033[H\033[2J%s  disp %s\n\n%s\n' "$(date '+%H:%M:%S')" "$VERSION" "$out"
    sleep "$sec"
  done
}

self_path() {
  local s
  s="$(command -v -- "$0" 2>/dev/null)" || s="$0"
  readlink -f -- "$s" 2>/dev/null || printf '%s' "$s"
}

cmd_config() {
  local me agent="${1:-}"
  me="$(self_path)"
  case "$agent" in
    claude)
      cat <<EOF
{
  "hooks": {
    "SessionStart":      [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "UserPromptSubmit":  [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "PermissionRequest": [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "Notification":      [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "PostToolUse":       [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "TaskCreated":       [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "TaskCompleted":     [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "SubagentStart":     [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "SubagentStop":      [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "Stop":              [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "StopFailure":       [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }],
    "SessionEnd":        [{ "hooks": [{ "type": "command", "command": "$me hook claude", "timeout": 5 }] }]
  }
}
EOF
      ;;
    codex)
      cat <<EOF
{
  "hooks": {
    "SessionStart":      [{ "hooks": [{ "type": "command", "command": "$me hook codex", "timeout": 5 }] }],
    "UserPromptSubmit":  [{ "hooks": [{ "type": "command", "command": "$me hook codex", "timeout": 5 }] }],
    "PermissionRequest": [{ "hooks": [{ "type": "command", "command": "$me hook codex", "timeout": 5 }] }],
    "PostToolUse":       [{ "hooks": [{ "type": "command", "command": "$me hook codex", "timeout": 5 }] }],
    "SubagentStart":     [{ "hooks": [{ "type": "command", "command": "$me hook codex", "timeout": 5 }] }],
    "SubagentStop":      [{ "hooks": [{ "type": "command", "command": "$me hook codex", "timeout": 5 }] }],
    "Stop":              [{ "hooks": [{ "type": "command", "command": "$me hook codex", "timeout": 5 }] }],
    "Interrupt":         [{ "hooks": [{ "type": "command", "command": "$me hook codex", "timeout": 3 }] }],
    "SessionEnd":        [{ "hooks": [{ "type": "command", "command": "$me hook codex", "timeout": 3 }] }]
  }
}
EOF
      ;;
    gemini)
      cat <<EOF
{
  "hooks": {
    "SessionStart": [{ "matcher": "*", "hooks": [{ "name": "disp", "type": "command", "command": "$me hook gemini", "timeout": 5000 }] }],
    "BeforeAgent":  [{ "matcher": "*", "hooks": [{ "name": "disp", "type": "command", "command": "$me hook gemini", "timeout": 5000 }] }],
    "AfterTool":    [{ "matcher": "*", "hooks": [{ "name": "disp", "type": "command", "command": "$me hook gemini", "timeout": 5000 }] }],
    "Notification": [{ "matcher": "*", "hooks": [{ "name": "disp", "type": "command", "command": "$me hook gemini", "timeout": 5000 }] }],
    "AfterAgent":   [{ "matcher": "*", "hooks": [{ "name": "disp", "type": "command", "command": "$me hook gemini", "timeout": 5000 }] }],
    "SessionEnd":   [{ "matcher": "*", "hooks": [{ "name": "disp", "type": "command", "command": "$me hook gemini", "timeout": 5000 }] }]
  }
}
EOF
      ;;
    *)
      echo "использование: disp config claude|codex|gemini" >&2
      exit 2
      ;;
  esac
}

# Connects the hooks to the agent settings idempotently: adds only the missing entries, leaves
# other hooks and the other keys alone, and makes a <file>.bak-disp copy before writing.
cmd_install() {
  need_jq
  local agent="${1:-}" file hint
  case "$agent" in
    claude)
      file="${DISP_CLAUDE_SETTINGS:-$HOME/.claude/settings.json}"
      hint="Открытые сессии Claude Code подхватят хуки после /hooks или перезапуска."
      ;;
    codex)
      file="${DISP_CODEX_HOOKS:-$HOME/.codex/hooks.json}"
      hint="Открой /hooks в Codex и подтверди доверие: без этого он хуки пропускает."
      ;;
    gemini)
      file="${DISP_GEMINI_SETTINGS:-$HOME/.gemini/settings.json}"
      hint="Новые сессии Gemini CLI подхватят хуки при запуске."
      ;;
    *)
      echo "использование: disp install claude|codex|gemini" >&2
      exit 2
      ;;
  esac
  local block new
  block="$(cmd_config "$agent")"
  if [ ! -s "$file" ]; then
    mkdir -p -- "$(dirname -- "$file")" && printf '%s\n' "$block" >"$file" || {
      echo "disp: не удалось записать $file" >&2
      exit 1
    }
    echo "создан $file"
    echo "$hint"
    return 0
  fi
  new="$(jq --argjson b "$block" '
    reduce ($b.hooks | to_entries[]) as $e (.;
      ($e.value[0].hooks[0].command) as $cmd
      | if ([(.hooks[$e.key] // [])[] | .hooks[]? | .command] | index($cmd)) != null then .
        else .hooks[$e.key] = ((.hooks[$e.key] // []) + $e.value) end)' "$file" 2>/dev/null)" || new=""
  [ -n "$new" ] || {
    echo "disp: $file не читается как JSON-объект, ничего не изменено" >&2
    exit 1
  }
  if [ "$(jq -cS . "$file")" = "$(jq -cS . <<<"$new")" ]; then
    echo "хуки disp уже подключены в $file, изменений нет"
    return 0
  fi
  cp -p -- "$file" "$file.bak-disp" || {
    echo "disp: не удалось сделать копию $file.bak-disp, ничего не изменено" >&2
    exit 1
  }
  printf '%s\n' "$new" >"$file.tmp.$$" && {
    chmod --reference="$file" "$file.tmp.$$" 2>/dev/null
    mv -f "$file.tmp.$$" "$file"
  } || {
    rm -f -- "$file.tmp.$$"
    echo "disp: не удалось записать $file" >&2
    exit 1
  }
  echo "хуки disp добавлены в $file (копия: $file.bak-disp)"
  echo "$hint"
}

cmd_doctor() {
  local t a last
  echo "disp $VERSION"
  echo "скрипт:    $(self_path)"
  echo "состояние: $STATE_DIR"
  echo "настройки: $CONF_FILE$([ -r "$CONF_FILE" ] || printf ' (нет файла)')"
  for t in jq flock git notify-send curl; do
    if command -v "$t" >/dev/null 2>&1; then echo "  ok   $t"; else echo "  нет  $t"; fi
  done
  command -v jq >/dev/null 2>&1 || return 0
  load_conf
  echo "Telegram:  $([ -n "${DISP_TG_TOKEN:-}" ] && [ -n "${DISP_TG_CHAT:-}" ] && echo настроен || echo 'не настроен')"
  for a in claude codex gemini; do
    last="$(all_states | jq -Rrn --arg a "$a" --argjson now "$(now_ts)" '
      [inputs | fromjson? // empty | select(.agent == $a) | .updated] | max
      | if . == null then "событий не было"
        else "последнее событие \((($now - .) / 60) | floor) мин назад" end')"
    printf '  %-7s %s\n' "$a" "$last"
  done
  if [ -s "$STATE_DIR/hook.log" ]; then
    echo "последние строки hook.log:"
    tail -n 5 "$STATE_DIR/hook.log" | sed 's/^/  /'
  fi
}

usage() {
  cat <<EOF
disp $VERSION — диспетчер сессий AI-агентов

  disp               таблица незакрытых сессий (то же, что disp ls)
  disp ls [-a]       -a: показать и принятые; --json: сырые данные
  disp watch [сек]   живая таблица (для отдельной панели)
  disp show <id>     подробности: промпт, последний ответ, подзадачи
  disp ok <id|задача>...   принять результат (строка уходит из списка)
  disp ok --ended    принять все закрытые сессии; --done: все законченные
  disp ok -f <id>    принять активную сессию (если она на самом деле мертва)
  disp name <id> <текст>   дать строке понятное название
  disp log [N]       журнал смен статуса: что происходило, пока тебя не было
  disp gc [дней]     удалить принятые и пустые записи старше N дней (7)
  disp install <claude|codex|gemini>  подключить хуки к настройкам агента
                     (добавляет только недостающее, делает копию .bak-disp)
  disp config <claude|codex|gemini>   напечатать блок хуков для агента
  disp doctor        проверка окружения и того, какие агенты шлют события
  disp hook <agent>  вызывается хуками агента, вручную не нужен
EOF
}

main() {
  local cmd="${1:-ls}"
  [ $# -gt 0 ] && shift
  case "$cmd" in
    hook) cmd_hook "$@" ;;
    ls | list) cmd_ls "$@" ;;
    watch) cmd_watch "$@" ;;
    show) cmd_show "$@" ;;
    ok | accept) cmd_ok "$@" ;;
    name) cmd_name "$@" ;;
    log) cmd_log "$@" ;;
    gc) cmd_gc "$@" ;;
    config) cmd_config "$@" ;;
    install) cmd_install "$@" ;;
    doctor) cmd_doctor ;;
    -h | --help | help) usage ;;
    -V | --version) echo "disp $VERSION" ;;
    *)
      usage >&2
      exit 2
      ;;
  esac
}

main "$@"
```

## Appendix B. Tests

```bash title="test.sh"
#!/usr/bin/env bash
# Tests of disp on simulated hook events. Run: ./test.sh [path to disp]
set -u
DISP="${1:-$(dirname "$(readlink -f "$0")")/disp}"
T="$(mktemp -d)"
export DISP_STATE_DIR="$T/state" DISP_CONFIG="$T/env" DISP_DESKTOP=0 DISP_COLOR=0 COLUMNS=140
export DISP_TRAY=0   # a panel opens the tray icon on the real desktop, and it outlives the panel
export DISP_PANE_TITLE=0   # the tests do not query the real zellij; section 12 puts in its own
export DISP_CONTAINERS=0   # agents in containers on this machine do not get into the test list
export DISP_LANG=ru   # the expectations are written in Russian; section 5 checks other languages
export CODEX_HOME="$T/codex"   # look for Codex child agents in the test directory, not the real one
export XDG_STATE_HOME="$T/xdg"
# The real zellij is never asked, not even for the screen of an agy pane: a stub that
# fails stands first in PATH. Sections that need zellij put their own stub before it.
mkdir -p "$T/nozellij"
printf '#!/bin/sh\nexit 1\n' >"$T/nozellij/zellij"
chmod +x "$T/nozellij/zellij"
export PATH="$T/nozellij:$PATH"
NOTES="$T/notes.log"
cat >"$T/notify.sh" <<EOF
#!/usr/bin/env bash
printf '%s | %s\n' "\$1" "\$2" >>"$NOTES"
EOF
chmod +x "$T/notify.sh"
export DISP_NOTIFY_CMD="$T/notify.sh"
unset ZELLIJ ZELLIJ_SESSION_NAME ZELLIJ_PANE_ID TMUX TERM_PROGRAM VSCODE_PID VSCODE_IPC_HOOK VSCODE_IPC_HOOK_CLI VSCODE_CWD GHOSTTY_RESOURCES_DIR DISP_TASK CLAUDE_PROJECT_DIR DISP_PANE_LABEL
# The app that runs the agent running these tests says nothing about the simulated sessions.
unset CLAUDE_CODE_ENTRYPOINT CODEX_INTERNAL_ORIGINATOR_OVERRIDE

pass=0 fail=0
ok() { pass=$((pass + 1)); printf '  ok   %s\n' "$1"; }
no() { fail=$((fail + 1)); printf '  FAIL %s\n       %s\n' "$1" "${2:-}"; }
check() { # check <description> <expected> <actual>
  if [ "$2" = "$3" ]; then ok "$1"; else no "$1" "ожидалось [$2], получено [$3]"; fi
}
has() { # has <description> <substring> <text>
  case "$3" in *"$2"*) ok "$1" ;; *) no "$1" "нет [$2] в: $3" ;; esac
}
hasnt() {
  case "$3" in *"$2"*) no "$1" "лишнее [$2] в: $3" ;; *) ok "$1" ;; esac
}
field() { jq -r "$2" "$DISP_STATE_DIR/sessions/$1.json" 2>/dev/null; }
settle() { sleep 0.3; }

# Working directories: two worktree-like repositories.
mkdir -p "$T/nbx-142" "$T/site-31"
git -C "$T/nbx-142" init -q -b nbx-142 2>/dev/null
git -C "$T/site-31" init -q -b main 2>/dev/null

CA="aaaaaaaa-1111-4111-8111-00000000a1b2"   # Claude, task nbx-142
CB="019a0000-0000-7000-8000-0000000c0de1"   # Codex,  task nbx-142 (UUIDv7: a common prefix)
CC="019a0000-0000-7000-8000-0000000c0de2"   # Codex,  task site-31
GD="gemini-session-d4"                       # Gemini, task site-31

ev() { # ev <agent> <json>  [env...]
  local agent="$1" json="$2"
  shift 2
  printf '%s' "$json" | env "$@" "$DISP" hook "$agent"
}

echo "== 1. Claude Code: полный цикл с подзадачами и разрешением"
export DISP_NOW=1000
Z=(ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=3)
out="$(ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"SessionStart\",\"source\":\"startup\"}" "${Z[@]}")"
check "SessionStart: stdout пуст" "" "$out"
check "SessionStart: статус idle" "idle" "$(field "claude-$CA" .status)"
check "задача = имя каталога репозитория" "nbx-142" "$(field "claude-$CA" .task)"
check "где = zellij:сессия#панель" "zellij:main#3" "$(field "claude-$CA" .where)"

out="$(ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Собери билд под macOS\\nи подпиши его\"}" "${Z[@]}")"
check "UserPromptSubmit: stdout пуст (иначе попал бы в контекст Claude)" "" "$out"
check "статус working" "working" "$(field "claude-$CA" .status)"
check "название из первого промпта, в одну строку" "Собери билд под macOS и подпиши его" "$(field "claude-$CA" .title)"

for i in 1 2 3; do
  ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"TaskCreated\",\"task_id\":\"$i\",\"task_subject\":\"Шаг $i\"}" "${Z[@]}"
done
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"TaskCompleted\",\"task_id\":\"1\",\"task_subject\":\"Шаг 1\"}" "${Z[@]}"
check "подзадачи: 3 создано" "3" "$(field "claude-$CA" '.subtasks | length')"
check "подзадачи: 1 закрыта" "1" "$(field "claude-$CA" '[.subtasks[] | select(.d)] | length')"

export DISP_NOW=1100
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PermissionRequest\",\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"codesign\"}}" "${Z[@]}"
check "PermissionRequest: waiting" "waiting" "$(field "claude-$CA" .status)"
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"Notification\",\"notification_type\":\"permission_prompt\",\"message\":\"Claude needs your permission to use Bash\"}" "${Z[@]}"
settle
check "уведомление «ждёт» ровно одно (PermissionRequest + Notification не дублируют)" "1" "$(grep -c '✋' "$NOTES" 2>/dev/null)"
has "в уведомлении задача, агент и место" "nbx-142 · Claude ждёт тебя · разрешение: Bash · zellij:main#3" "$(cat "$NOTES")"

ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Bash\",\"tool_input\":{},\"tool_response\":{}}" "${Z[@]}"
check "PostToolUse после разрешения: снова working" "working" "$(field "claude-$CA" .status)"

export DISP_NOW=1900
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"Stop\",\"last_assistant_message\":\"Билд готов: dist/Nebularix.dmg\",\"background_tasks\":[{\"id\":\"b1\"}]}" "${Z[@]}"
settle
check "Stop: done" "done" "$(field "claude-$CA" .status)"
check "Stop: фоновые задачи посчитаны" "1" "$(field "claude-$CA" .bg)"
has "длинный ход: уведомление о завершении с длительностью" "✅ nbx-142 · Claude закончил ход (15м) · в фоне: 1" "$(cat "$NOTES")"

export DISP_NOW=2000
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"Notification\",\"notification_type\":\"idle_prompt\",\"message\":\"Claude is waiting for your input\"}" "${Z[@]}"
check "idle_prompt не превращает done в waiting" "done" "$(field "claude-$CA" .status)"

echo "== 2. Codex: вторая сессия той же задачи, ждёт разрешения"
export DISP_NOW=2100
V=(TERM_PROGRAM=vscode)
out="$(ev codex "{\"session_id\":\"$CB\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"SessionStart\",\"source\":\"startup\",\"model\":\"gpt\"}" "${V[@]}")"
check "Codex SessionStart: stdout пуст (иначе стал бы developer-контекстом)" "" "$out"
ev codex "{\"session_id\":\"$CB\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Проверь подпись и нотаризацию\"}" "${V[@]}"
ev codex "{\"session_id\":\"$CB\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PermissionRequest\",\"tool_name\":\"Bash\"}" "${V[@]}"
check "Codex: waiting" "waiting" "$(field "codex-$CB" .status)"
check "Codex: где = vscode" "vscode" "$(field "codex-$CB" .where)"
# Codex from VS Code: the extension server runs the hooks, and the session has no terminal
# window. The place is vscode, even when the editor was started from a zellij pane and the
# server inherited its variables.
EXT="$T/vscode/extensions/openai.chatgpt-9.9.9/bin/codex" VS="$(mktemp -d)"
printf '%s' "{\"session_id\":\"$CB\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Сделай ревью\"}" |
  env "${Z[@]}" DISP_STATE_DIR="$VS" \
    bash -c 'exec -a "$0" bash -c "\"\$0\" hook codex; true" "$1" app-server' "$EXT" "$DISP"
check "Codex из VS Code (хук под сервером расширения): где = vscode" "vscode" \
  "$(DISP_STATE_DIR="$VS" field "codex-$CB" .where)"
# An agent inside a desktop app has no terminal pane, even when the app was started from a
# zellij pane and the hook inherits its variables: `disp yes` must not press Enter there.
app() { # app <agent> <sid> <variable of the app>: a permission request in the store $VS
  printf '%s' "{\"session_id\":\"$2\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PermissionRequest\",\"tool_name\":\"Bash\"}" |
    env "${Z[@]}" "$3" DISP_STATE_DIR="$VS" "$DISP" hook "$1"
}
app codex 019a0000-0000-7000-8000-00000000a991 "CODEX_INTERNAL_ORIGINATOR_OVERRIDE=Codex Desktop"
check "Codex в приложении ChatGPT: где = chatgpt" "chatgpt" \
  "$(DISP_STATE_DIR="$VS" field codex-019a0000-0000-7000-8000-00000000a991 .where)"
app claude aaaaaaaa-1111-4111-8111-00000000a992 CLAUDE_CODE_ENTRYPOINT=claude-desktop
check "Claude Code в Claude Desktop: где = claude-desktop" "claude-desktop" \
  "$(DISP_STATE_DIR="$VS" field claude-aaaaaaaa-1111-4111-8111-00000000a992 .where)"
app claude aaaaaaaa-1111-4111-8111-00000000a993 CLAUDE_CODE_ENTRYPOINT=claude-vscode
check "Claude Code из расширения VS Code: где = vscode" "vscode" \
  "$(DISP_STATE_DIR="$VS" field claude-aaaaaaaa-1111-4111-8111-00000000a993 .where)"
app claude aaaaaaaa-1111-4111-8111-00000000a994 CLAUDE_CODE_ENTRYPOINT=cli
check "Claude Code в терминале: где = панель zellij" "zellij:main#3" \
  "$(DISP_STATE_DIR="$VS" field claude-aaaaaaaa-1111-4111-8111-00000000a994 .where)"
has "disp yes не жмёт Enter в приложение ChatGPT" "эта сессия не в zellij: chatgpt" \
  "$(DISP_STATE_DIR="$VS" "$DISP" yes 00a991 2>&1)"
has "disp yes не жмёт Enter в Claude Desktop" "эта сессия не в zellij: claude-desktop" \
  "$(DISP_STATE_DIR="$VS" "$DISP" yes 00a992 2>&1)"

echo "== 3. Codex: третья сессия, другая задача, короткий ход"
export DISP_NOW=2200
ev codex "{\"session_id\":\"$CC\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Поправь цены на странице\"}" ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=7
export DISP_NOW=2230
before="$(wc -l <"$NOTES")"
ev codex "{\"session_id\":\"$CC\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"Stop\",\"last_assistant_message\":\"Готово\"}" ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=7
settle
check "короткий ход (30с): без уведомления" "$before" "$(wc -l <"$NOTES")"
check "событие без SessionStart всё равно создаёт строку" "done" "$(field "codex-$CC" .status)"
check "ветка main не дописывается к имени" "site-31" "$(field "codex-$CC" .task)"

echo "== 4. Gemini CLI: свои имена событий, stdout = JSON"
export DISP_NOW=2300
out="$(ev gemini "{\"session_id\":\"$GD\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"SessionStart\",\"source\":\"startup\",\"timestamp\":\"2026-11-14T10:00:00Z\"}")"
check "Gemini: stdout = {}" "{}" "$out"
ev gemini "{\"session_id\":\"$GD\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"BeforeAgent\",\"prompt\":\"Сгенерируй варианты заголовка\"}" >/dev/null
check "BeforeAgent: working" "working" "$(field "gemini-$GD" .status)"
ev gemini "{\"session_id\":\"$GD\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"Notification\",\"notification_type\":\"ToolPermission\",\"message\":\"Allow write_file?\"}" >/dev/null
check "Notification ToolPermission: waiting" "waiting" "$(field "gemini-$GD" .status)"
ev gemini "{\"session_id\":\"$GD\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"AfterTool\",\"tool_name\":\"write_file\"}" >/dev/null
check "AfterTool: working" "working" "$(field "gemini-$GD" .status)"
ev gemini "{\"session_id\":\"$GD\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"AfterAgent\",\"prompt_response\":\"Вот пять вариантов\"}" >/dev/null
check "AfterAgent: done" "done" "$(field "gemini-$GD" .status)"
ev gemini "{\"session_id\":\"$GD\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"SessionEnd\",\"reason\":\"exit\"}" >/dev/null
check "SessionEnd: ended, но не принято (строгий режим по умолчанию)" "true/false" "$(field "gemini-$GD" '"\(.ended)/\(.accepted)"')"

echo "== 5. Таблица"
export DISP_NOW=2400
tbl="$("$DISP" ls)"
echo "$tbl" | sed 's/^/     | /'
check "строки не шире терминала" "0" "$(echo "$tbl" | jq -R --argjson w "$COLUMNS" 'select(length > $w)' | wc -l)"
check "при узкой панели тоже" "0" "$(COLUMNS=96 "$DISP" ls | jq -R 'select(length > 96)' | wc -l)"
has "сводка" "ждут тебя: 1 · работают: 0 · молчат: 0 · готово: 3" "$tbl"
has "таблица по-английски" "waiting: 1 · working: 0" "$(DISP_LANG=en "$DISP" ls)"
has "таблица по-украински" "ЗАВДАННЯ" "$(DISP_LANG=uk "$DISP" ls)"
printf 'DISP_LANG=uk\n' >"$T/env-uk"
has "язык из файла настроек" "мова: uk" "$(DISP_LANG= DISP_CONFIG="$T/env-uk" "$DISP" doctor)"
printf 'DISP_LANG=uk\nDISP_LANG=\nDISP_LANG=en\n' >"$T/env-twice"
has "ключ задан в файле дважды — действует последняя строка" "language: en" "$(DISP_LANG= DISP_CONFIG="$T/env-twice" "$DISP" doctor)"
has "язык системы" "ЗАВДАННЯ" "$(DISP_LANG= LANGUAGE= LC_ALL= LC_MESSAGES= LANG=uk_UA.UTF-8 "$DISP" ls)"
has "чужой язык системы — английский" "TASK" "$(DISP_LANG= LANGUAGE= LC_ALL= LC_MESSAGES= LANG=de_DE.UTF-8 "$DISP" ls)"
check "первой идёт ждущая сессия" "0c0de1" "$(echo "$tbl" | sed -n 3p | awk '{print $1}')"
has "короткие ID различают сессии с общим префиксом UUIDv7" "0c0de2" "$tbl"
has "подзадачи и фон в таблице" "1/3 ф1" "$tbl"
has "закрытая сессия помечена" "закрыта" "$tbl"
hasnt "без цветовых кодов вне терминала" $'\033' "$tbl"
has "с цветом по запросу" $'\033[1;33m' "$(DISP_COLOR=1 "$DISP" ls)"
check "--json отдаёт массив из 4 строк" "4" "$("$DISP" ls --json | jq length)"

echo "== 6. Приёмка"
"$DISP" ok 00a1b2 >/dev/null
hasnt "принятая сессия ушла из списка" "00a1b2" "$("$DISP" ls)"
has "но видна с -a" "[убрано]" "$("$DISP" ls -a)"
"$DISP" ok --ended >/dev/null
hasnt "ok --ended принял закрытую" "gemini" "$("$DISP" ls)"
"$DISP" ok site-31 >/dev/null
hasnt "ok <задача> принимает все её сессии" "0c0de2" "$("$DISP" ls)"
msg="$("$DISP" ok nbx-142 2>&1)"; rc=$?
has "ok не прячет сессию, которая ждёт тебя" "пропущено (ещё ждёт тебя)" "$msg"
has "ждущая сессия осталась в списке" "0c0de1" "$("$DISP" ls)"
"$DISP" ok nosuch >/dev/null 2>&1
check "ok по несуществующему id: код 1" "1" "$?"
export DISP_NOW=2500
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Теперь залей на R2\"}" "${Z[@]}"
has "новый промпт возвращает принятую сессию в список" "● работает" "$("$DISP" ls | grep 00a1b2)"
check "название не перетирается следующим промптом" "Собери билд под macOS и подпиши его" "$(field "claude-$CA" .title)"

msg="$("$DISP" ok 00a1b2 2>&1)"; rc=$?
check "ok по работающей сессии: отказ" "1" "$rc"
"$DISP" ok -f 00a1b2 >/dev/null 2>&1
hasnt "ok -f прячет работающую" "00a1b2" "$("$DISP" ls)"
export DISP_NOW=2520
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"Stop\"}" "${Z[@]}"
has "завершение хода возвращает строку, даже если её спрятали" "✓ ГОТОВО" "$("$DISP" ls | grep 00a1b2)"
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Read\",\"agent_id\":\"sub-1\"}" "${Z[@]}"
check "инструмент фонового субагента не оживляет законченный ход" "done" "$(field "claude-$CA" .status)"
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"Notification\",\"notification_type\":\"elicitation_complete\"}" "${Z[@]}"
check "посторонние типы уведомлений статус не меняют" "done" "$(field "claude-$CA" .status)"
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Bash\"}" "${Z[@]}"
check "свой инструмент после Stop (автопродолжение): снова working" "working" "$(field "claude-$CA" .status)"
export DISP_NOW=2530

echo "== 7. Молчащие, прерванные, show, name"
export DISP_NOW=$((2530 + 31 * 60))
has "working без событий 31 мин, процесс агента неизвестен = молчит" "? молчит" "$("$DISP" ls | grep 00a1b2)"
ev claude "{\"session_id\":\"$CA\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"SessionEnd\",\"reason\":\"other\"}" "${Z[@]}"
has "сессия закрыта посреди работы = ПРЕРВАНА" "x ПРЕРВАНА" "$("$DISP" ls | grep 00a1b2)"
"$DISP" name 00a1b2 "macOS-билд Nebularix" >/dev/null
sh="$("$DISP" show 00a1b2)"
has "show: название" "macOS-билд Nebularix" "$sh"
has "show: последний ответ агента" "Билд готов: dist/Nebularix.dmg" "$sh"
has "show: подзадачи" "[x] Шаг 1" "$sh"
has "show: последний промпт" "Теперь залей на R2" "$sh"

lg="$("$DISP" log 50)"
has "журнал: ход Claude закончен" "nbx-142  работает → ГОТОВО  (zellij:main#3)" "$lg"
has "журнал: Codex ждёт" "codex  nbx-142  работает → ЖДЁТ  (vscode)" "$lg"
has "журнал: закрытие сессии" "→ закрыта" "$lg"
check "журнал: только смены статуса, без дублей" "0" "$(jq -c 'select(.from == .to)' "$DISP_STATE_DIR/events.jsonl" | wc -l)"
hasnt "в журнале нет текста промптов" "Собери билд" "$(cat "$DISP_STATE_DIR/events.jsonl")"

echo "== 8. StopFailure и авто-приёмка по выходу"
export DISP_NOW=5000
S5="bbbbbbbb-2222-4222-8222-00000000e5e5"
ev claude "{\"session_id\":\"$S5\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Долгая задача\"}"
ev claude "{\"session_id\":\"$S5\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"StopFailure\",\"error\":\"rate_limit\"}"
settle
check "StopFailure: error" "error" "$(field "claude-$S5" .status)"
has "StopFailure: уведомление" "⛔ site-31 · Claude: rate_limit" "$(cat "$NOTES")"
S6="cccccccc-3333-4333-8333-00000000f6f6"
ev claude "{\"session_id\":\"$S6\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"x\"}" DISP_AUTO_OK_ON_EXIT=1
ev claude "{\"session_id\":\"$S6\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"Stop\"}" DISP_AUTO_OK_ON_EXIT=1
ev claude "{\"session_id\":\"$S6\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"SessionEnd\",\"reason\":\"prompt_input_exit\"}" DISP_AUTO_OK_ON_EXIT=1
check "DISP_AUTO_OK_ON_EXIT=1: явный выход принимает done-сессию" "true" "$(field "claude-$S6" .accepted)"

echo "== 9. Устойчивость: хук никогда не мешает агенту"
out="$(printf '' | "$DISP" hook claude)"; rc=$?
check "пустой stdin: код 0, stdout пуст" "0/" "$rc/$out"
out="$(printf 'это не json {{{' | "$DISP" hook codex)"; rc=$?
check "битый JSON: код 0, stdout пуст" "0/" "$rc/$out"
out="$(printf '[1,2,3]' | "$DISP" hook gemini)"; rc=$?
check "JSON-массив вместо объекта: код 0, Gemini получает {}" "0/{}" "$rc/$out"
out="$(printf '{"hook_event_name":"PreCompact","session_id":"x"}' | "$DISP" hook claude)"; rc=$?
check "неизвестное событие: игнорируется" "0/" "$rc/$out"
big="$(head -c 400000 /dev/zero | tr '\0' 'a')"
out="$(printf '{"session_id":"%s","cwd":"%s","hook_event_name":"PostToolUse","tool_response":{"content":"%s"}}' "$S5" "$T/site-31" "$big" | "$DISP" hook claude)"; rc=$?
check "payload 400 КБ: код 0" "0/" "$rc/$out"
check "payload 400 КБ: состояние обновлено" "working" "$(field "claude-$S5" .status)"
printf 'мусор' >"$DISP_STATE_DIR/sessions/claude-$S6.json"
ev claude "{\"session_id\":\"$S6\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"после порчи\"}"
check "битый файл состояния: строка пересоздана" "working" "$(field "claude-$S6" .status)"
printf 'мусор\n' >"$DISP_STATE_DIR/sessions/zzz-broken.json"
"$DISP" ls >/dev/null 2>&1
check "битый чужой файл не ломает ls" "0" "$?"
out="$(printf '{"cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"без id"}' "$T/site-31" | "$DISP" hook codex)"; rc=$?
check "нет session_id: код 0" "0/" "$rc/$out"
out="$(printf '{"session_id":"../../etc/x y","cwd":"/nonexistent/dir","hook_event_name":"SessionStart"}' | "$DISP" hook claude)"; rc=$?
check "опасный session_id и несуществующий cwd: код 0" "0/" "$rc/$out"
check "файлы состояния только внутри каталога сессий" "0" "$(find "$T" -name '*.json' -not -path "$DISP_STATE_DIR/sessions/*" | wc -l)"
out="$(printf '{"session_id":"ro","hook_event_name":"SessionStart"}' | DISP_STATE_DIR=/proc/nope "$DISP" hook claude 2>/dev/null)"; rc=$?
check "недоступный каталог состояния: код 0" "0/" "$rc/$out"
mkdir -p "$T/bin"
for t in cat mkdir date tr cut basename dirname readlink; do ln -s "$(command -v "$t")" "$T/bin/$t"; done
# the bash version is run through bash by its full path, the compiled one directly
RUN=("$DISP")
[ "$(head -c 2 "$DISP")" = '#!' ] && RUN=("$(command -v bash)" "$DISP")
out="$(printf '{"session_id":"nojq","hook_event_name":"SessionStart"}' | PATH="$T/bin" "${RUN[@]}" hook gemini 2>/dev/null)"; rc=$?
check "нет jq в PATH: код 0, Gemini получает {}" "0/{}" "$rc/$out"

echo "== 10. Параллельные события одной сессии (flock)"
export DISP_NOW=6000
S7="dddddddd-4444-4444-8444-0000000a7a7a"
ev claude "{\"session_id\":\"$S7\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"много подзадач\"}"
for i in $(seq 1 30); do
  ev claude "{\"session_id\":\"$S7\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"TaskCreated\",\"task_id\":\"t$i\",\"task_subject\":\"п$i\"}" &
done
wait
check "30 одновременных TaskCreated: ничего не потеряно" "30" "$(field "claude-$S7" '.subtasks | length')"

echo "== 11. Codex: прерывание хода (Interrupt) и конец сессии (SessionEnd)"
export DISP_NOW=6500
S9="019a0000-0000-7000-8000-0000000c9c9c"
ev codex "{\"session_id\":\"$S9\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Долгий рефакторинг\"}"
before="$(wc -l <"$NOTES")"
export DISP_NOW=6900
out="$(ev codex "{\"session_id\":\"$S9\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"Interrupt\",\"turn_id\":\"t1\"}")"
settle
check "Interrupt: stdout пуст (простой текст для Codex здесь недопустим)" "" "$out"
check "Interrupt: активный ход снят с «работает», но не принят" "done/ход прерван/false" "$(field "codex-$S9" '"\(.status)/\(.detail)/\(.accepted)"')"
check "Interrupt: без уведомления (ты сам у клавиатуры)" "$before" "$(wc -l <"$NOTES")"
has "прерванный ход остаётся в списке с пометкой" "ход прерван · Долгий рефакторинг" "$("$DISP" ls | grep 0c9c9c)"
ev codex "{\"session_id\":\"$S9\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"Interrupt\",\"turn_id\":\"t1\"}"
check "повторный Interrupt вне хода ничего не меняет" "6900" "$(field "codex-$S9" .done_at)"
ev codex "{\"session_id\":\"$S9\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"SessionEnd\",\"reason\":\"exit\"}"
check "Codex SessionEnd: сессия закрыта, строка не принята" "true/false" "$(field "codex-$S9" '"\(.ended)/\(.accepted)"')"
check "config codex: подключены Interrupt и SessionEnd" "true" "$("$DISP" config codex | jq '.hooks | has("Interrupt") and has("SessionEnd")')"
check "config codex: таймаут Interrupt и SessionEnd не больше 3 с (предел Codex)" "3" "$("$DISP" config codex | jq '[.hooks.Interrupt[0].hooks[0].timeout, .hooks.SessionEnd[0].hooks[0].timeout] | max')"

echo "== 12. Название сессии от самого агента"
export DISP_NOW=6950
SA="ffffffff-6666-4666-8666-0000000d1d1d"
TR="$T/tr-a.jsonl"
printf '%s\n' '{"type":"user","message":"x"}' '{"type":"ai-title","aiTitle":"Сборка и подпись macOS-билда","sessionId":"x"}' >"$TR"
ev claude "{\"session_id\":\"$SA\",\"cwd\":\"$T/nbx-142\",\"transcript_path\":\"$TR\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"ну давай, собери уже как-нибудь\"}"
check "Claude: название из ai-title транскрипта, а не из промпта" "Сборка и подпись macOS-билда" "$(field "claude-$SA" .title)"
printf '%s\n' '{"type":"custom-title","customTitle":"Релиз 1.4 \"mac\"","sessionId":"x"}' '{"type":"ai-title","aiTitle":"Сборка и подпись macOS-билда","sessionId":"x"}' >>"$TR"
ev claude "{\"session_id\":\"$SA\",\"cwd\":\"$T/nbx-142\",\"transcript_path\":\"$TR\",\"hook_event_name\":\"Stop\"}"
check "Claude: /rename (custom-title) важнее ai-title" 'Релиз 1.4 "mac"' "$(field "claude-$SA" .title)"
"$DISP" name 0d1d1d "жду билд из CI" >/dev/null
ev claude "{\"session_id\":\"$SA\",\"cwd\":\"$T/nbx-142\",\"transcript_path\":\"$TR\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"ещё раз\"}"
ev claude "{\"session_id\":\"$SA\",\"cwd\":\"$T/nbx-142\",\"transcript_path\":\"$TR\",\"hook_event_name\":\"Stop\"}"
check "название, заданное через disp name, агент не перетирает" "жду билд из CI" "$(field "claude-$SA" .title)"
SB="ffffffff-6666-4666-8666-0000000d2d2d"
TRB="$T/tr-b.jsonl"
printf '%s\n' '{"type":"user","message":"x"}' >"$TRB"
ev claude "{\"session_id\":\"$SB\",\"cwd\":\"$T/nbx-142\",\"transcript_path\":\"$TRB\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Обнови зависимости\"}"
check "названия в транскрипте ещё нет: показываем первый промпт" "Обнови зависимости" "$(field "claude-$SB" .title)"
printf '%s\n' '{"type":"ai-title","aiTitle":"Обновление зависимостей","sessionId":"x"}' >>"$TRB"
ev claude "{\"session_id\":\"$SB\",\"cwd\":\"$T/nbx-142\",\"transcript_path\":\"$TRB\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Bash\"}"
check "название появилось посреди хода: подхватывается на событии инструмента" "Обновление зависимостей" "$(field "claude-$SB" .title)"
mkdir -p "$T/fakezj"
cat >"$T/fakezj/zellij" <<'EOF'
#!/usr/bin/env bash
printf 'PANE_ID  TYPE  TITLE\nterminal_7  terminal  ⠙ Починить импорт цен | site-31\nterminal_8  terminal  rock@host:~/projects\n'
EOF
chmod +x "$T/fakezj/zellij"
SC="019a0000-0000-7000-8000-0000000d3d3d"
ev codex "{\"session_id\":\"$SC\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"глянь, что там\"}" ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=7 DISP_PANE_TITLE=1 PATH="$T/fakezj:$PATH"
check "Codex: название из заголовка панели zellij, без спиннера и имени проекта" "Починить импорт цен" "$(field "codex-$SC" .title)"
SD="019a0000-0000-7000-8000-0000000d4d4d"
ev codex "{\"session_id\":\"$SD\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"глянь, что там\"}" ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=8 DISP_PANE_TITLE=1 PATH="$T/fakezj:$PATH"
check "заголовок оболочки (user@host:путь) названием не считается" "глянь, что там" "$(field "codex-$SD" .title)"

echo "== 13. Настройки, права, config, gc, doctor"
printf '# комментарий\nDISP_NOTIFY_MIN_SEC=5\nEVIL=$(touch %s/pwned)\nDISP_STALE_MIN="1"\n' "$T" >"$DISP_CONFIG"
export DISP_NOW=7000
S8="eeeeeeee-5555-4555-8555-0000000b8b8b"
ev claude "{\"session_id\":\"$S8\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"порог из файла\"}"
export DISP_NOW=7010
ev claude "{\"session_id\":\"$S8\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"Stop\"}"
settle
has "порог уведомления читается из файла настроек" "закончил ход (10с)" "$(tail -n 1 "$NOTES")"
check "файл настроек не исполняется как shell" "нет" "$([ -e "$T/pwned" ] && echo да || echo нет)"
check "файлы состояния закрыты от чужих (600)" "600" "$(stat -c %a "$DISP_STATE_DIR/sessions/claude-$S8.json")"
for a in claude codex gemini; do
  "$DISP" config "$a" | jq -e '.hooks | length > 0' >/dev/null 2>&1
  check "config $a: валидный JSON" "0" "$?"
done
has "config: абсолютный путь к скрипту" "$(readlink -f "$DISP") hook codex" "$("$DISP" config codex)"
CS="$T/agent-conf/settings.json"
mkdir -p "$T/agent-conf"
printf '{"model":"x","hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/bin/true"}]}]}}\n' >"$CS"
DISP_CLAUDE_SETTINGS="$CS" "$DISP" install claude >/dev/null
check "install: чужой хук и остальные ключи сохранены, наш добавлен" "2/x/12" "$(jq -r '"\(.hooks.Stop | length)/\(.model)/\(.hooks | length)"' "$CS")"
check "install: копия прежнего файла" "1" "$(jq '.hooks.Stop | length' "$CS.bak-disp")"
has "install: повторный запуск сообщает, что менять нечего" "изменений нет" "$(DISP_CLAUDE_SETTINGS="$CS" "$DISP" install claude)"
check "install: повторный запуск ничего не дублирует" "2" "$(jq '.hooks.Stop | length' "$CS")"
# An update moved the program (Nix store, Homebrew Cellar). The hook of the earlier install
# gets the new path where it stands and keeps what the user set on it.
jq '.hooks.Stop[1] = {matcher: "x", hooks: [{type: "command", command: "/nix/store/old-disp/bin/disp hook claude", timeout: 30}]}' "$CS" >"$CS.old" && mv "$CS.old" "$CS"
has "install: о смене пути сообщает как об обновлении" "обновлены" "$(DISP_CLAUDE_SETTINGS="$CS" "$DISP" install claude)"
check "install: хук прежней установки получил новый путь на своём месте" "2/0/x/30" \
  "$(jq -r '[(.hooks.Stop | length), ([.. | .command? // empty | select(startswith("/nix/store/old-disp"))] | length), .hooks.Stop[1].matcher, .hooks.Stop[1].hooks[0].timeout] | join("/")' "$CS")"
check "install: новый путь — путь этой программы" "$(readlink -f "$DISP") hook claude" "$(jq -r '.hooks.Stop[1].hooks[0].command' "$CS")"
check "install: прежние копии настроек сохраняются" "1/2" "$(jq '.hooks.Stop | length' "$CS.1.bak-disp")/$(jq '.hooks.Stop | length' "$CS.bak-disp")"
# A foreign command is not a disp hook because a disp path is among its arguments or
# because it ends the same way.
jq '.hooks.Stop += [{hooks: [{type: "command", command: "/usr/bin/printf %s /opt/tools/disp hook claude"}]}, {hooks: [{type: "command", command: "/usr/bin/logger done; /old/disp hook claude"}]}]' "$CS" >"$CS.old" && mv "$CS.old" "$CS"
has "install: чужие команды, похожие на хук disp, — не повод менять файл" "изменений нет" "$(DISP_CLAUDE_SETTINGS="$CS" "$DISP" install claude)"
check "install: чужие команды, похожие на хук disp, не тронуты" "4//usr/bin/printf %s /opt/tools/disp hook claude//usr/bin/logger done; /old/disp hook claude" \
  "$(jq -r '"\(.hooks.Stop | length)/\(.hooks.Stop[2].hooks[0].command)/\(.hooks.Stop[3].hooks[0].command)"' "$CS")"
# A settings file that is a symbolic link (stow, a dotfiles repository) stays a link: the
# hooks go to the file behind it.
mkdir -p "$T/dotfiles" "$T/agent-conf/linked"
printf '{"model":"y"}\n' >"$T/dotfiles/settings.json"
ln -s "$T/dotfiles/settings.json" "$T/agent-conf/linked/settings.json"
DISP_CLAUDE_SETTINGS="$T/agent-conf/linked/settings.json" "$DISP" install claude >/dev/null
check "install: ссылка на файл настроек остаётся ссылкой, хуки — в самом файле" "link/y/12" \
  "$([ -L "$T/agent-conf/linked/settings.json" ] && echo link)/$(jq -r '"\(.model)/\(.hooks | length)"' "$T/dotfiles/settings.json")"
# The file behind the link cannot be written, as when home-manager keeps it in the read-only
# store: install says so and changes nothing. Root writes anywhere, so it skips the check.
if [ "$(id -u)" != 0 ]; then
  mkdir -p "$T/store" "$T/agent-conf/managed"
  printf '{}\n' >"$T/store/settings.json"
  chmod 555 "$T/store"
  ln -s "$T/store/settings.json" "$T/agent-conf/managed/settings.json"
  out="$(DISP_CLAUDE_SETTINGS="$T/agent-conf/managed/settings.json" "$DISP" install claude 2>&1)"
  check "install: файл за ссылкой не записать — код 1, ничего не изменено" "1/{}/0" \
    "$?/$(cat "$T/store/settings.json")/$(find "$T/agent-conf/managed" "$T/store" -name '*bak-disp*' -o -name '*.tmp.*' | wc -l)"
  has "install: про ссылку сказано, куда она ведёт" "ссылка на $T/store/settings.json" "$out"
  chmod 755 "$T/store"
fi
DISP_CODEX_HOOKS="$T/agent-conf/new/hooks.json" "$DISP" install codex >/dev/null
check "install: если файла нет, он создаётся" "9" "$(jq '.hooks | length' "$T/agent-conf/new/hooks.json")"
printf 'не json' >"$CS"
DISP_CLAUDE_SETTINGS="$CS" "$DISP" install claude >/dev/null 2>&1
check "install: битый файл настроек не тронут, код 1" "1/не json" "$?/$(cat "$CS")"
export DISP_NOW=$((7010 + 8 * 86400))
"$DISP" gc 7 >/dev/null
check "gc удалил принятые старше 7 дней" "0" "$("$DISP" ls --json | jq '[.[] | select(.accepted)] | length')"
has "gc не трогает непринятые" "порог из файла" "$("$DISP" ls -a)"
has "doctor видит события агентов" "claude" "$("$DISP" doctor)"
echo "     hook.log:"; sed 's/^/     | /' "$DISP_STATE_DIR/hook.log" 2>/dev/null
check "в hook.log нет ошибок самого скрипта" "0" "$(grep -Ec 'unbound variable|syntax error|command not found|compile error' "$DISP_STATE_DIR/hook.log" 2>/dev/null | head -n 1)"

echo "== 14. Молчащая сессия: что с процессом агента"
# The Claude Code hook gets CLAUDE_PID and CLAUDE_CODE_SESSION_ID and remembers the agent
# process if the session id matches. A plain sleep plays the agent process here.
export DISP_NOW=20000
SP="cccccccc-3333-4333-8333-0000000057c4"
sleep 300 &
AGENT=$!
ev claude "{\"session_id\":\"$SP\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Долгая проверка\"}" "${Z[@]}" CLAUDE_CODE_SESSION_ID="$SP" CLAUDE_PID="$AGENT"
check "хук запомнил процесс агента своей сессии" "$AGENT" "$(field "claude-$SP" .process.pid)"
ev claude "{\"session_id\":\"$SP\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Read\"}" "${Z[@]}" CLAUDE_CODE_SESSION_ID="other" CLAUDE_PID="1"
check "хук из чужой сессии процесс не подменяет" "$AGENT" "$(field "claude-$SP" .process.pid)"
export DISP_NOW=$((20000 + 31 * 60))
has "молчит, агент жив, команд нет = завис" "? завис" "$("$DISP" ls | grep 0057c4)"
check "завис в --json" "stuck" "$("$DISP" ls --json | jq -r '.[] | select(.sid == "0057c4") | .view')"
kill "$AGENT"
wait "$AGENT" 2>/dev/null
row="$("$DISP" ls | grep 0057c4)"
has "молчит, процесса агента нет = ПРЕРВАНА" "x ПРЕРВАНА" "$row"
has "пометка о закрытом агенте" "агент закрыт" "$row"
"$DISP" ok 0057c4 >/dev/null
check "строку закрытого агента убирают без -f" "true" "$(field "claude-$SP" .accepted)"
# Claude Code runs an approved Bash command in a shell it starts itself, loading the
# snapshot of its settings first, and no hook comes until the command ends. Outside
# zellij, in VS Code say, that shell is the only sign that the request was answered. The
# start of a process is real time, so these hooks and sweeps run at the real time too.
cat >"$T/fake-claude" <<'FAKE'
#!/bin/bash
# fake-claude <dir> <session>: plays Claude Code. It runs the command in each file
# <dir>/run-* the way Claude Code runs a Bash command, in a shell of its own, and ends
# with its commands once <dir>/stop appears.
export CLAUDE_CODE_SESSION_ID="$2" CLAUDE_PID=$$
q="'\"'\"'"
while [ ! -e "$1/stop" ]; do
  for f in "$1"/run-*; do
    [ -e "$f" ] || continue
    c="$(cat "$f")"
    rm "$f"
    bash -c "source /nonexistent/.claude/shell-snapshots/snapshot-bash-1.sh 2>/dev/null || true && eval '${c//\'/$q}' < /dev/null" &
  done
  sleep 0.05
done
for shell in $(jobs -p); do pkill -P "$shell"; done
wait
FAKE
chmod +x "$T/fake-claude"
ran() { # ran <dir> <mark> <command>: fake-claude in <dir> runs <command>, and <mark> shows it runs
  printf '%s' "$3" >"$1/run-${2// /-}"
  for _ in $(seq 50); do pgrep -f "snapshot-bash-1.*$2" >/dev/null && return; sleep 0.1; done
}
if [ -r /proc/uptime ]; then
  SA="cccccccc-3333-4333-8333-0000000057c5"
  mkdir -p "$T/fc-$SA"
  "$T/fake-claude" "$T/fc-$SA" "$SA" &
  AGENT=$!
  sa() { # sa <event> <JSON fields>: an event of session SA in VS Code, at the real time
    DISP_NOW= ev claude "{\"session_id\":\"$SA\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"$1\",$2}" \
      "${V[@]}" CLAUDE_CODE_SESSION_ID="$SA" CLAUDE_PID="$AGENT"
  }
  sa UserPromptSubmit '"prompt":"Прогони полную проверку"'
  # A request to edit a file starts no command: another command of the session is no answer.
  sa PermissionRequest '"tool_name":"Edit","tool_input":{"file_path":"/w/a.rs"}'
  ran "$T/fc-$SA" "sleep 301" "sleep 301; echo 'side'"
  DISP_NOW= "$DISP" ls >/dev/null
  check "Claude в VS Code просит правку файла, идёт другая команда: ждёт" "waiting/vscode/1" \
    "$(field "claude-$SA" '"\(.status)/\(.where)/\(.asks | length)"')"
  sa PostToolUse '"tool_name":"Edit"'
  CMD="sleep 302; echo \"it's done\""
  sa PermissionRequest "\"tool_name\":\"Bash\",\"tool_input\":{\"command\":$(jq -n --arg c "$CMD" '$c')}"
  DISP_NOW= "$DISP" ls >/dev/null
  check "Claude в VS Code ждёт разрешения, команда не запущена: ждёт" "waiting/vscode" \
    "$(field "claude-$SA" '"\(.status)/\(.where)"')"
  ran "$T/fc-$SA" "sleep 303" "sleep 303; true"
  DISP_NOW= "$DISP" ls >/dev/null
  check "после запроса запущена другая команда, не та, что просили: ждёт" "waiting/1" \
    "$(field "claude-$SA" '"\(.status)/\(.asks | length)"')"
  ran "$T/fc-$SA" "sleep 302" "$CMD"
  DISP_NOW= "$DISP" ls >/dev/null
  check "разрешение дано, Claude запустил одобренную команду: работает, запрос закрыт" "working/0" \
    "$(field "claude-$SA" '"\(.status)/\(.asks | length)"')"
  # Another command only mentions an `eval` of the command asked for: Claude Code quotes
  # its whole text for its own `eval`, and the mention is part of it.
  sa PostToolUse '"tool_name":"Bash"'
  sa PermissionRequest '"tool_name":"Bash","tool_input":{"command":"sleep 306; true"}'
  ran "$T/fc-$SA" "sleep 307" 'sleep 307; : eval "sleep 306; true" here'
  DISP_NOW= "$DISP" ls >/dev/null
  check "другая команда лишь упоминает eval запрошенной: ждёт" "waiting/1" \
    "$(field "claude-$SA" '"\(.status)/\(.asks | length)"')"
  touch "$T/fc-$SA/stop"
  wait "$AGENT" 2>/dev/null
fi

echo "== 15. Claude: сессия ушла в фон"
# Claude Code goes on with the conversation in a new background session and appends
# continued-in to the transcript of the old one. The old session sends neither Stop nor
# SessionEnd, and when that record appears relative to the events of the new session is not
# defined: here it comes after the first of them.
export DISP_NOW=21000
CP="dddddddd-4444-4444-8444-0000000b0a11"   # the old one, in the pane
CN="eeeeeeee-5555-4555-8555-0000000b0a12"   # the background one, where the conversation goes on
CS="ffffffff-6666-4666-8666-0000000b0a13"   # a spare process that never got any work
TR="$T/claude-projects/-w"
mkdir -p "$TR"
printf '%s\n' "{\"type\":\"user\",\"cwd\":\"$T/site-31\"}" >"$TR/$CP.jsonl"
ev claude "{\"session_id\":\"$CP\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$TR/$CP.jsonl\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Поправь иконку\"}" "${Z[@]}"
spare() { # spare <json>: a hook under a Claude Code spare process (claude bg-spare --bg-spare …)
  printf '%s' "$1" | env "${Z[@]}" bash -c '"$0" hook claude; true' "$DISP" --bg-spare "$T/spare.sock"
}
spare "{\"session_id\":\"$CS\",\"cwd\":\"$T\",\"hook_event_name\":\"SessionStart\",\"source\":\"startup\"}"
spare "{\"session_id\":\"$CN\",\"cwd\":\"$T\",\"transcript_path\":\"$TR/$CN.jsonl\",\"hook_event_name\":\"SessionStart\",\"source\":\"startup\"}"
check "SessionStart запасного процесса строку не создаёт" "0" "$(ls "$DISP_STATE_DIR/sessions" | grep -c -e "$CS" -e "$CN")"
spare "{\"session_id\":\"$CN\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$TR/$CN.jsonl\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Edit\"}"
check "фоновая сессия появилась с первым настоящим событием" "working" "$(field "claude-$CN" .status)"
has "записи о передаче ещё нет: прежняя сессия в списке" "0b0a11" "$("$DISP" ls)"
printf '%s\n' "{\"type\":\"continued-in\",\"sessionId\":\"$CP\",\"continuedInSessionId\":\"$CN\"}" >>"$TR/$CP.jsonl"
hasnt "запись о передаче появилась: прежней сессии в списке нет" "0b0a11" "$("$DISP" ls)"
check "прежняя сессия закрыта и убрана из списка" "true/true/continued" "$(field "claude-$CP" '"\(.ended)/\(.accepted)/\(.end_reason)"')"
has "фоновая сессия осталась" "0b0a12" "$("$DISP" ls)"

echo "== 16. Агенты, которых запускает сессия"
# Claude Code: a meta.json for each subagent next to the transcript. Agents of the Agent
# tool (they have a toolUseId) get "finished" when they end.
export DISP_NOW=22000
CA2="abababab-7777-4777-8777-0000000a9e01"
TA="$TR/$CA2/subagents"
mkdir -p "$TA"
printf '%s\n' "{\"type\":\"user\",\"cwd\":\"$T/site-31\"}" >"$TR/$CA2.jsonl"
stop2() { # stop2 <DISP_NOW>: the end of a turn of session CA2
  DISP_NOW="$1" ev claude "{\"session_id\":\"$CA2\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$TR/$CA2.jsonl\",\"hook_event_name\":\"Stop\",\"last_assistant_message\":\"Готово\"}" "${Z[@]}"
}
prompt2() { # prompt2 <DISP_NOW>: a new turn of session CA2
  DISP_NOW="$1" ev claude "{\"session_id\":\"$CA2\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$TR/$CA2.jsonl\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Опиши виджеты\"}" "${Z[@]}"
}
agent2() { # agent2 <id> <meta.json> <last transcript record>
  printf '%s' "$2" >"$TA/agent-$1.meta.json"
  printf '%s\n%s\n' '{"type":"user"}' "$3" >"$TA/agent-$1.jsonl"
}
TOOLREC='{"type":"assistant","message":{"stop_reason":"tool_use"}}'
ENDREC='{"type":"assistant","message":{"stop_reason":"end_turn"}}'
prompt2 22000
agent2 a1 '{"agentType":"general-purpose","description":"Survey wiki","requestShape":"background","toolUseId":"toolu_1"}' "$TOOLREC"
before="$(wc -l <"$NOTES")"
stop2 22300
settle
check "ход ждёт фонового агента: сессия работает" "working" "$(field "claude-$CA2" .status)"
check "о конце хода, который ждёт агентов, не сообщаем" "$before" "$(wc -l <"$NOTES")"
row="$("$DISP" ls)"
has "агент виден строкой под сессией" "└ ● general-purpose: Survey wiki" "$row"
has "колонка подзадач считает агента" "— а1" "$(printf '%s\n' "$row" | grep 0a9e01)"
agent2 a1 '{"agentType":"general-purpose","description":"Survey wiki","requestShape":"background","toolUseId":"toolu_1","finished":true}' "$ENDREC"
hasnt "закончивший агент под сессией не виден" "└ ● general-purpose" "$("$DISP" ls)"
has "в подробностях он отмечен законченным" "✓ general-purpose: Survey wiki" "$("$DISP" show 0a9e01)"
stop2 22500
settle
check "агенты закончили, ход окончен" "done" "$(field "claude-$CA2" .status)"
has "уведомление о конце хода — теперь" "закончил ход (8м)" "$(tail -n 1 "$NOTES")"
# A workflow agent gets no such mark: that it is working is only a guess, and the turn is not
# held on a guess.
prompt2 23000
agent2 w1 '{"agentType":"general-purpose","name":"/code-review 61","requestShape":"background"}' "$TOOLREC"
stop2 23300
check "агент без отметки об окончании ход не держит" "done" "$(field "claude-$CA2" .status)"
# The turn waited for an agent, the agent finished, and Claude Code is silent: the sweep ends
# the turn.
prompt2 24000
agent2 a3 '{"agentType":"Explore","description":"Find icons","requestShape":"background","toolUseId":"toolu_3"}' "$TOOLREC"
printf '%s\n' "$ENDREC" >>"$TR/$CA2.jsonl"
stop2 24300
check "второй ход ждёт агента" "working" "$(field "claude-$CA2" .status)"
agent2 a3 '{"agentType":"Explore","description":"Find icons","requestShape":"background","toolUseId":"toolu_3","finished":true}' "$ENDREC"
# Claude Code went on with the turn by itself and started a long command: there are no hooks
# until the command finishes.
printf '%s\n' "$TOOLREC" >>"$TR/$CA2.jsonl"
before="$(wc -l <"$NOTES")"
DISP_NOW=$(($(date +%s) + 120)) "$DISP" ls >/dev/null
settle
check "Claude Code продолжил ход своей командой: ход не окончен" "working" "$(field "claude-$CA2" .status)"
check "и уведомления нет" "$before" "$(wc -l <"$NOTES")"
printf '%s\n' "$ENDREC" >>"$TR/$CA2.jsonl"
DISP_NOW=$(($(date +%s) + 120)) "$DISP" ls >/dev/null
settle
check "ответ закончен, Claude Code молчит: ход окончен сверкой" "done" "$(field "claude-$CA2" .status)"
check "и об этом пришло уведомление" "$((before + 1))" "$(wc -l <"$NOTES")"
# Codex: the rollout of a child agent refers to the parent session.
CX="019a0000-0000-7000-8000-0000000c0de9"
ev codex "{\"session_id\":\"$CX\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Проверь ошибки\"}" "${Z[@]}"
mkdir -p "$CODEX_HOME/sessions/2026/11/22"
printf '%s\n%s\n' "{\"type\":\"session_meta\",\"payload\":{\"id\":\"child-1\",\"source\":{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"$CX\",\"agent_path\":\"/root/errors\",\"agent_nickname\":\"Newton\"}}}}}" '{"type":"event_msg","payload":{"type":"task_started"}}' >"$CODEX_HOME/sessions/2026/11/22/rollout-2026-11-22T10-00-00-child-1.jsonl"
has "дочерний агент Codex виден под сессией" "└ ● Newton: errors" "$("$DISP" ls)"
# A child agent asks for permission in the session of its parent, with its own thread in
# agent_id. The session waits until that thread goes on, whatever the parent does meanwhile.
cx() { # cx <DISP_NOW> <event> <JSON fields>: an event of session CX
  DISP_NOW="$1" ev codex "{\"session_id\":\"$CX\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"$2\",$3}" "${Z[@]}"
}
cx 22100 PermissionRequest '"tool_name":"exec_command","agent_id":"child-1","agent_type":"default"'
settle
check "дочерний агент Codex просит разрешения: сессия ждёт" "waiting" "$(field "codex-$CX" .status)"
check "и видно, кто просит" "разрешение для Newton: exec_command" "$(field "codex-$CX" .detail)"
has "уведомление называет агента" "разрешение для Newton" "$(tail -n 1 "$NOTES")"
cx 22110 PostToolUse '"tool_name":"exec_command"'
check "инструмент родителя ожидание не снимает" "waiting" "$(field "codex-$CX" .status)"
cx 22200 Stop '"last_assistant_message":"Проверил"'
check "конец хода родителя ожидание не снимает" "waiting" "$(field "codex-$CX" .status)"
cx 22210 PostToolUse '"tool_name":"exec_command","agent_id":"child-1","agent_type":"default"'
check "агент получил ответ, ход родителя уже окончен: готово" "done" "$(field "codex-$CX" .status)"
# The parent goes on after its Stop: once the child is answered, the parent is working.
cx 22300 UserPromptSubmit '"prompt":"Проверь ещё раз"'
cx 22310 PermissionRequest '"tool_name":"exec_command","agent_id":"child-1","agent_type":"default"'
cx 22320 Stop '"last_assistant_message":"Проверил"'
cx 22330 PostToolUse '"tool_name":"exec_command"'
check "родитель продолжил после конца хода: сессия всё ещё ждёт" "waiting" "$(field "codex-$CX" .status)"
cx 22340 PostToolUse '"tool_name":"exec_command","agent_id":"child-1","agent_type":"default"'
check "агент получил ответ, родитель продолжает: работает" "working" "$(field "codex-$CX" .status)"
# Codex reports no end of a child agent: a turn aborted while the agent asked leaves its
# request open. The sweep closes it by the rollout of the agent, once that shows the very
# turn of the request completed or aborted.
CR="$CODEX_HOME/sessions/2026/11/22/rollout-2026-11-22T10-00-00-child-1.jsonl"
turn() { printf '{"type":"event_msg","payload":{"type":"%s","turn_id":"%s"}}\n' "$1" "$2" >>"$CR"; }
asked() { cx "$1" PermissionRequest "\"tool_name\":\"exec_command\",\"agent_id\":\"child-1\",\"agent_type\":\"default\",\"turn_id\":\"$2\""; }
asked 22400 t-1
turn task_started t-1
cx 22410 Stop '"last_assistant_message":"Проверил"'
DISP_NOW=22420 "$DISP" ls >/dev/null
check "ход запроса агента ещё идёт: запрос открыт" "waiting" "$(field "codex-$CX" .status)"
turn turn_aborted t-1
turn task_started t-2
DISP_NOW=22430 "$DISP" ls >/dev/null
check "ход запроса прерван, агент начал следующий: запрос закрыт, ход родителя окончен — готово" \
  "done//{}" "$(field "codex-$CX" '"\(.status)/\(.detail)/\(.asks // {})"')"
asked 22440 t-3
turn task_complete t-2
DISP_NOW=22450 "$DISP" ls >/dev/null
check "конец прежнего хода агента не закрывает запрос из нового" "waiting" "$(field "codex-$CX" .status)"
# A revert goes on in a new rollout of the thread, and the turn ends there.
CR="$CODEX_HOME/sessions/2026/11/22/rollout-2026-11-22T10-05-00-child-1_r-2.jsonl"
turn task_started t-3
turn turn_aborted t-3
DISP_NOW=22460 "$DISP" ls >/dev/null
check "ход нового запроса прерван в журнале после отката: запрос закрыт" "done" "$(field "codex-$CX" .status)"
# Codex runs no hook when a turn ends with an error, such as a spent usage limit: it only
# writes the end of the turn, with the error, to the rollout of the session. The sweep
# ends that turn as failed, with until when the limit is spent.
CE="019a0000-0000-7000-8000-0000000c0dea"
CER="$CODEX_HOME/sessions/2026/11/22/rollout-2026-11-22T11-00-00-$CE.jsonl"
: >"$CER"
ce() { # ce <DISP_NOW> <event> <JSON fields>: an event of session CE
  DISP_NOW="$1" ev codex "{\"session_id\":\"$CE\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$CER\",\"hook_event_name\":\"$2\",$3}" "${Z[@]}"
}
ce 22500 UserPromptSubmit '"prompt":"Сделай ревью","turn_id":"u-1"'
ce 22510 PostToolUse '"tool_name":"exec_command","turn_id":"u-1"'
# A tool of a child agent names the child's rollout: the session keeps its own.
DISP_NOW=22512 ev codex "{\"session_id\":\"$CE\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$CODEX_HOME/sessions/2026/11/22/rollout-2026-11-22T11-01-00-ce-child.jsonl\",\"hook_event_name\":\"PostToolUse\",\"agent_id\":\"ce-child\",\"agent_type\":\"default\",\"tool_name\":\"exec_command\",\"turn_id\":\"c-1\"}" "${Z[@]}"
printf '%s\n' '{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":100.0,"resets_at":1796888967}}}}' >>"$CER"
DISP_NOW=22520 "$DISP" ls >/dev/null
check "ход Codex идёт, журнал о конце молчит: работает" "working/u-1" "$(field "codex-$CE" '"\(.status)/\(.turn_id)"')"
before="$(wc -l <"$NOTES")"
printf '%s\n' '{"type":"event_msg","payload":{"type":"task_complete","turn_id":"u-1","last_agent_message":null,"error":{"message":"You have hit your usage limit.","codex_error_info":"usage_limit_exceeded"}}}' >>"$CER"
DISP_NOW=22530 "$DISP" ls >/dev/null
settle
check "ход Codex оборвался ошибкой лимита без хука: сбой" "error" "$(field "codex-$CE" .status)"
has "и видно, до какого времени исчерпан лимит" "лимит исчерпан до " "$(field "codex-$CE" .detail)"
check "и пришло одно уведомление о сбое" "$((before + 1))" "$(wc -l <"$NOTES")"
has "уведомление со знаком сбоя" "⛔" "$(tail -n 1 "$NOTES")"
# Codex runs no hook when you answer its request: the next one, PostToolUse, comes when
# the approved command ends, many minutes later for a long one. Codex reports its own
# state to its terminal (OSC 7501), and zellij 0.46 lists it for the pane: blocked while
# the request is open, working once it is answered. The sweep reads it with
# `zellij action list-panes` and takes the request as answered.
CQ="019a0000-0000-7000-8000-0000000c0dee"
QZ=(ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=21)
cq() { # cq <DISP_NOW> <event> <JSON fields>: an event of session CQ in pane main#21
  DISP_NOW="$1" ev codex "{\"session_id\":\"$CQ\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"$2\",$3}" "${QZ[@]}"
}
ZS="$T/statuszj"
mkdir -p "$ZS"
cat >"$ZS/zellij" <<EOF
#!/bin/sh
# on-list runs once, while the sweep waits for the listing.
if [ "\$4 \$5" = "list-panes -j" ]; then
  [ -x "$ZS/on-list" ] && "$ZS/on-list"
  exec cat "$ZS/panes.json"
fi
exit 1
EOF
chmod +x "$ZS/zellij"
reported() { # reported <pane> <state> <app> <ms>: the last report of the program in the pane
  printf '[{"id":%s,"is_plugin":false,"program_status":[{"id":null,"state":"%s","app":"%s","updated_ms":%s}]}]' \
    "$1" "$2" "$3" "$4" >"$ZS/panes.json"
}
swept() { DISP_NOW="$1" PATH="$ZS:$PATH" "$DISP" ls >/dev/null; }
cq 22600 UserPromptSubmit '"prompt":"Запусти долгую проверку","turn_id":"q-1"'
reported 21 Working codex 22610300
# The request is compared with the report to the millisecond (`DISP_NOW` takes a fraction).
cq 22610.5 PermissionRequest '"tool_name":"Bash","turn_id":"q-1"'
swept 22611
check "working из времени до запроса — не ответ: ждёт" "waiting/1" \
  "$(field "codex-$CQ" '"\(.status)/\(.asks | length)"')"
reported 21 Blocked codex 22610600
swept 22612
check "Codex ждёт разрешения, панель сообщает blocked: ждёт" "waiting" "$(field "codex-$CQ" .status)"
# A child agent goes on meanwhile: its hook changes the record, not the request.
cq 22630 PostToolUse '"tool_name":"exec_command","agent_id":"q-child","agent_type":"default","turn_id":"qc-1"'
reported 21 Working claude-code 22631000
swept 22632
check "working от другой программы в панели: ждёт" "waiting" "$(field "codex-$CQ" .status)"
before="$(wc -l <"$NOTES")"
# You answered within the second of the request. Codex reports a state only when it
# changes, so this report stays the last one all through the command, older than the
# hook of the child agent.
reported 21 Working codex 22610900
swept 22640
settle
check "разрешение дано в ту же секунду, хук дочернего агента позже: работает, запрос закрыт" "working/0" \
  "$(field "codex-$CQ" '"\(.status)/\(.asks | length)"')"
check "и без нового уведомления" "$before" "$(wc -l <"$NOTES")"
# Claude Code reports its state the same way, by the name claude-code.
CQL="0c1d2e3f-0000-4000-8000-00000000c39a"
QL=(ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=22)
DISP_NOW=22700 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Собери архив\"}" "${QL[@]}"
DISP_NOW=22710 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PermissionRequest\",\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"sleep 304; true\"}}" "${QL[@]}"
reported 22 Blocked claude-code 22710300
# What Claude Code reports outweighs its commands: while it reports blocked, even the
# command it asked to run, started by another call of the same message, is no answer.
if [ -r /proc/uptime ]; then
  mkdir -p "$T/fc-$CQL"
  "$T/fake-claude" "$T/fc-$CQL" "$CQL" &
  AGENT=$!
  ran "$T/fc-$CQL" "sleep 304" "sleep 304; true"
fi
swept 22720
check "Claude ждёт разрешения, панель сообщает blocked: ждёт" "waiting" "$(field "claude-$CQL" .status)"
reported 22 Working claude-code 22730000
swept 22731
check "разрешение Claude дано, Claude сообщает working: работает" "working/0" \
  "$(field "claude-$CQL" '"\(.status)/\(.asks | length)"')"
if [ -r /proc/uptime ]; then
  touch "$T/fc-$CQL/stop"
  wait "$AGENT" 2>/dev/null
fi
# Escape stops a turn of Claude Code with no hook: it reports idle at once. The sweep
# takes it once the report has stayed for two seconds, and only if it came after the
# second the turn began in (22700).
reported 22 Idle claude-code 22700500
swept 22740
check "idle в секунду начала хода: работает" "working" "$(field "claude-$CQL" .status)"
reported 22 Idle claude-code 22750000
swept 22751
check "idle держится меньше двух секунд: работает" "working" "$(field "claude-$CQL" .status)"
# A late hook of the tool you stopped changes the record after the report: the bound
# is the start of the turn, not the last change.
DISP_NOW=22751 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Bash\"}" "${QL[@]}"
before="$(wc -l <"$NOTES")"
swept 22753
settle
check "Claude прерван Escape, сообщает idle: ход прерван" "done/ход прерван" \
  "$(field "claude-$CQL" '"\(.status)/\(.detail)"')"
check "и без уведомления" "$before" "$(wc -l <"$NOTES")"
# A late hook of the stopped tool itself sets the session back to work; the agent is
# idle, as its report says, and the sweep ends the turn again.
DISP_NOW=22755 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Bash\"}" "${QL[@]}"
check "поздний хук прерванного инструмента: снова работает" "working" "$(field "claude-$CQL" .status)"
swept 22757
settle
check "и тот же idle снова заканчивает ход" "done/ход прерван" \
  "$(field "claude-$CQL" '"\(.status)/\(.detail)"')"
# A child agent asks after the turn was stopped: the session waits for it, and the
# report that stopped the turn, still the last one, does not end it again.
DISP_NOW=22760 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PermissionRequest\",\"tool_name\":\"Read\",\"agent_id\":\"sub-q\",\"agent_type\":\"general-purpose\"}" "${QL[@]}"
check "дочерний агент спросил после прерванного хода: ждёт" "waiting/1" \
  "$(field "claude-$CQL" '"\(.status)/\(.asks | length)"')"
swept 22765
check "старый idle не стирает его запрос и не заканчивает ход заново" "waiting/1/22757" \
  "$(field "claude-$CQL" '"\(.status)/\(.asks | length)/\(.done_at)"')"
# A late hook of the stopped tool after the child asked: the turn of the session is
# ended again, and the child's request stays; the session is done once the child goes
# on.
DISP_NOW=22766 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Bash\"}" "${QL[@]}"
swept 22768
check "поздний хук после запроса дочернего: запрос остаётся" "waiting/1/true" \
  "$(field "claude-$CQL" '"\(.status)/\(.asks | length)/\(.turn_over // false)"')"
DISP_NOW=22769 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Read\",\"agent_id\":\"sub-q\",\"agent_type\":\"general-purpose\"}" "${QL[@]}"
check "дочерний пошёл дальше: готово" "done/0" \
  "$(field "claude-$CQL" '"\(.status)/\(.asks | length)"')"
# The child asks after Escape, before the sweep has read the report: the sweep ends the
# turn of the session and keeps the request. The child, a background agent, goes on and
# stays counted.
DISP_NOW=22770 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Ещё раз\"}" "${QL[@]}"
DISP_NOW=22771 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"SubagentStart\",\"agent_id\":\"sub-q\",\"agent_type\":\"general-purpose\"}" "${QL[@]}"
reported 22 Idle claude-code 22775000
DISP_NOW=22778 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PermissionRequest\",\"tool_name\":\"Read\",\"agent_id\":\"sub-q\",\"agent_type\":\"general-purpose\"}" "${QL[@]}"
swept 22780
check "запрос дочернего до первого чтения idle: остаётся, агент в счёте" "waiting/1/true/1" \
  "$(field "claude-$CQL" '"\(.status)/\(.asks | length)/\(.turn_over // false)/\(.subagents)"')"
DISP_NOW=22781 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Read\",\"agent_id\":\"sub-q\",\"agent_type\":\"general-purpose\"}" "${QL[@]}"
check "и после дочернего — готово, агент ещё в счёте" "done/0/1" \
  "$(field "claude-$CQL" '"\(.status)/\(.asks | length)/\(.subagents)"')"
DISP_NOW=22782 ev claude "{\"session_id\":\"$CQL\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"SubagentStop\",\"agent_id\":\"sub-q\",\"agent_type\":\"general-purpose\"}" "${QL[@]}"
check "агент закончил: счёт пуст" "done/0" "$(field "claude-$CQL" '"\(.status)/\(.subagents)"')"
# Another session comes to the pane while the sweep waits for the listing of zellij,
# and the idle it reports as it starts is the last report: the turn of the old session
# is not ended by it. The pane is judged again under the lock, by fresh records.
CQX="0c1d2e3f-0000-4000-8000-00000000c41a"
CQY="0c1d2e3f-0000-4000-8000-00000000c41b"
QX=(ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=24)
DISP_NOW=22800 ev claude "{\"session_id\":\"$CQX\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Проверь логи\"}" "${QX[@]}"
reported 24 Idle claude-code 22810000
cat >"$ZS/on-list" <<EOF
#!/bin/sh
rm -f "$ZS/on-list"
printf '%s' '{"session_id":"$CQY","cwd":"$T/nbx-142","hook_event_name":"SessionStart","source":"startup"}' |
  env ${QX[*]} DISP_NOW=22812 "$DISP" hook claude
EOF
chmod +x "$ZS/on-list"
swept 22815
check "в панель пришла другая сессия, пока читался zellij: ход старой не прерван" "working" \
  "$(field "claude-$CQX" .status)"
check "а новая записана" "idle/zellij:main#24" "$(field "claude-$CQY" '"\(.status)/\(.where)"')"
# Codex writes an aborted turn to its rollout: its idle is not read.
reported 21 Idle codex 22750000
swept 22760
check "idle Codex не прерывает его ход" "working" "$(field "codex-$CQ" .status)"

echo "== 17. Claude: ход ждёт фоновую команду"
# Claude Code lists the background tasks at the end of a turn: when they finish, it goes on
# with the turn by itself, with a task notification. While the turn waits, it is not over.
export DISP_NOW=26000
CB3="abababab-8888-4888-8888-0000000b9f03"
printf '%s\n' "{\"type\":\"user\",\"cwd\":\"$T/site-31\"}" "$ENDREC" >"$TR/$CB3.jsonl"
ev3() { # ev3 <DISP_NOW> <event> <JSON fields>: an event of session CB3
  DISP_NOW="$1" ev claude "{\"session_id\":\"$CB3\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$TR/$CB3.jsonl\",\"hook_event_name\":\"$2\",$3}" "${Z[@]}"
}
SHELLTASK='{"id":"b2v6","type":"shell","status":"running","description":"Full checks for build 0.1.094","command":"make test"}'
ev3 26000 UserPromptSubmit '"prompt":"Прогони проверки и закоммить"'
before="$(wc -l <"$NOTES")"
ev3 26600 Stop "\"last_assistant_message\":\"Идёт прогон, после него закоммичу\",\"background_tasks\":[$SHELLTASK]"
settle
check "ход ждёт фоновую команду: не готово" "working" "$(field "claude-$CB3" .status)"
row="$("$DISP" ls | grep 0b9f03)"
has "строка — в фоне" "◐ в фоне" "$row"
has "и видно, чего ждёт" "Full checks for build 0.1.094" "$row"
check "о конце хода, который ждёт команду, не сообщаем" "$before" "$(wc -l <"$NOTES")"
ev3 26660 Notification '"notification_type":"idle_prompt","message":"Claude is waiting for your input"'
check "напоминание о простое ожидание не прерывает" "working" "$(field "claude-$CB3" .status)"
ev3 26840 UserPromptSubmit '"prompt":"<task-notification> <task-id>b2v6</task-id> <status>completed</status> </task-notification>","origin":"system"'
check "уведомление о задаче продолжает тот же ход" "26000" "$(field "claude-$CB3" .turn_started)"
check "и не подменяет запрос человека" "Прогони проверки и закоммить" "$(field "claude-$CB3" .last_prompt)"
# There were two background tasks: the notification about the second one comes while
# Claude Code is still answering.
ev3 26870 UserPromptSubmit '"prompt":"<task-notification> <task-id>b3k9</task-id> <status>completed</status> </task-notification>","origin":"system"'
check "второе уведомление о задаче — тот же ход" "26000" "$(field "claude-$CB3" .turn_started)"
ev3 26900 Stop '"last_assistant_message":"Закоммитил","background_tasks":[]'
settle
check "ход окончен" "done" "$(field "claude-$CB3" .status)"
has "уведомление — за весь ход" "закончил ход (15м)" "$(tail -n 1 "$NOTES")"
# A server in the background does not end: a turn that waits longer than the silence threshold
# is ended by the sweep.
ev3 27000 UserPromptSubmit '"prompt":"Подними сервер"'
ev3 27300 Stop '"background_tasks":[{"id":"b7","type":"shell","status":"running","command":"npm run dev"}]'
settle
check "сервер в фоне: ход пока ждёт" "working" "$(field "claude-$CB3" .status)"
before="$(wc -l <"$NOTES")"
DISP_NOW=$(($(date +%s) + 120)) "$DISP" ls >/dev/null
settle
check "порог молчания прошёл: ход окончен сверкой" "done" "$(field "claude-$CB3" .status)"
has "уведомление говорит, что в фоне осталось" "в фоне: 1" "$(tail -n 1 "$NOTES")"
check "уведомление одно" "$((before + 1))" "$(wc -l <"$NOTES")"

echo "== 18. Antigravity CLI: свои имена событий, stdout пуст"
# agy sends camelCase fields; a model call with invocationNum 0 starts the turn.
AG="0c1d2e3f-0000-4000-8000-00000000a6f1"
AGT="$T/agy/brain/$AG/transcript_full.jsonl"
mkdir -p "$(dirname "$AGT")"
printf '%s\n' '{"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>Почини импорт</USER_REQUEST>"}' \
  '{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command"}]}' \
  '{"step_index":2,"type":"PLANNER_RESPONSE","content":"Импорт починен"}' >"$AGT"
ag() { # ag <now> <event> [fields…]: an event of session $AG in pane main#5
  DISP_NOW="$1" ev agy "{\"conversationId\":\"${AGC:-$AG}\",\"rootConversationId\":\"$AG\",\"cwd\":\"$T/site-31\",\"transcriptPath\":\"$AGT\",\"hookEventName\":\"$2\",\"lastUserInput\":\"Почини импорт\"${3:+,$3}}" ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=5
}
out="$(ag 30000 SessionStart)"
check "agy SessionStart: stdout пуст" "" "$out"
check "agy SessionStart: idle в своей панели" "idle/zellij:main#5" "$(field "agy-$AG" '"\(.status)/\(.where)"')"
out="$(ag 30001 PreInvocation '"invocationNum":0')"
check "agy: первый вызов модели начинает ход" "working/30001" "$(field "agy-$AG" '"\(.status)/\(.turn_started)"')"
check "agy: промпт из lastUserInput" "Почини импорт" "$(field "agy-$AG" .last_prompt)"
ag 30005 PreInvocation '"invocationNum":1'
ag 30006 PostToolUse '"toolCall":{"name":"run_command"}'
check "agy: следующий вызов модели — тот же ход" "working/30001" "$(field "agy-$AG" '"\(.status)/\(.turn_started)"')"
# A subagent is a conversation of its own under the root one: its turn end is not the session's.
AGC="0c1d2e3f-0000-4000-8000-00000000a6f2" ag 30006 PostToolUse '"toolCall":{"name":"view_file"}'
check "agy: субагент виден под строкой сессии" "1/Почини импорт" \
  "$(field "agy-$AG" '"\([.agents[] | select(.running)] | length)/\(.agents[0].what)"')"
AGC="0c1d2e3f-0000-4000-8000-00000000a6f2" ag 30007 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":true'
check "agy: конец хода субагента не кончает ход сессии" "working/0" \
  "$(field "agy-$AG" '"\(.status)/\([.agents[] | select(.running)] | length)"')"
out="$(ag 30200 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":true')"
settle
check "agy Stop: done, stdout пуст" "done/" "$(field "agy-$AG" .status)/$out"
check "agy: ответ из транскрипта" "Импорт починен" "$(field "agy-$AG" .last_reply)"
has "agy: уведомление о конце хода" "Antigravity закончил ход (3м)" "$(tail -n 1 "$NOTES")"
ag 30300 PreInvocation '"invocationNum":0'
ag 30310 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":false'
check "agy: фоновая работа держит ход" "working" "$(field "agy-$AG" .status)"
ag 30400 PreInvocation
ag 30410 Stop '"terminationReason":"USER_CANCELED"'
check "agy: отмена — ход прерван" "done/ход прерван" "$(field "agy-$AG" '"\(.status)/\(.detail)"')"
ag 30500 PreInvocation
ag 30510 Stop '"terminationReason":"ERROR","error":"generating and executing: transport error (HTTP 429): Individual quota reached. Resets in 4h.: RESOURCE_EXHAUSTED (code 429)"'
check "agy: сбой с понятной причиной" "error/Individual quota reached. Resets in 4h." "$(field "agy-$AG" '"\(.status)/\(.detail)"')"
AGC="0c1d2e3f-0000-4000-8000-00000000a6f2" ag 30520 PostToolUse
check "agy: работа субагента не снимает сбой сессии" "error/Individual quota reached. Resets in 4h." "$(field "agy-$AG" '"\(.status)/\(.detail)"')"
ag 30600 PreInvocation
ag 30610 Stop '"terminationReason":"MAX_TOKEN_BUDGET_EXCEEDED","fullyIdle":true'
check "agy: предел токенов — сбой с причиной" "error/превышен бюджет токенов" "$(field "agy-$AG" '"\(.status)/\(.detail)"')"
# A turn held for background work that the session stays silent on is ended by the sweep
# (DISP_STALE_MIN=1 from section 13; the transcript is fresh, hence the real clock).
ag 30700 PreInvocation
ag 30710 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":false'
check "agy: ход ждёт фоновую работу" "working" "$(field "agy-$AG" .status)"
DISP_NOW=$(($(date +%s) + 30)) "$DISP" ls >/dev/null
check "agy: пока молчание короче порога, ход ждёт" "working" "$(field "agy-$AG" .status)"
DISP_NOW=$(($(date +%s) + 120)) "$DISP" ls >/dev/null
settle
check "agy: молчание дольше порога — ход окончен сверкой" "done" "$(field "agy-$AG" .status)"
# Escape in the middle of a command: agy 1.5 runs no hook and reports idle (section 16
# has the stand-in zellij). As a turn begins it reports idle for half a second, in the
# second of the hook, and then working. The turn above ended by the real clock, so this
# one begins after it.
AE=$(($(date +%s) + 200))
ag "$AE" PreInvocation '"invocationNum":0'
reported 5 Idle antigravity "${AE}200"
swept $((AE + 5))
check "agy: idle в начале хода — не прерывание" "working" "$(field "agy-$AG" .status)"
reported 5 Idle antigravity "$((AE + 10))000"
# A child agent's hook after the report does not hide it.
AGC="0c1d2e3f-0000-4000-8000-00000000a6f2" ag $((AE + 11)) PostToolUse '"toolCall":{"name":"view_file"}'
swept $((AE + 13))
settle
check "agy: Escape, сообщает idle — ход прерван" "done/ход прерван" "$(field "agy-$AG" '"\(.status)/\(.detail)"')"
# The Antigravity app keeps its transcripts apart from the CLI: such a session has no pane.
AGA="0c1d2e3f-0000-4000-8000-00000000a6f3"
printf '{"conversationId":"%s","cwd":"%s","transcriptPath":"%s/.gemini/antigravity/brain/%s/transcript_full.jsonl","hookEventName":"PreInvocation","lastUserInput":"x"}' \
  "$AGA" "$T/site-31" "$T" "$AGA" | env ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=5 "$DISP" hook agy
check "agy в приложении Antigravity: место — приложение" "antigravity" "$(field "agy-$AGA" .where)"
printf '{"conversationId":"k1","rootConversationId":"%s","cwd":"%s","hookEventName":"PostToolUse"}' \
  "$AGA" "$T/site-31" | env ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=5 "$DISP" hook agy
check "agy: событие субагента не уводит сессию в панель" "antigravity" "$(field "agy-$AGA" .where)"
# agy sends no end of the session: once the agy process is gone, the session is closed.
# A script named agy stands in for it: it runs the hook and, while $AGY_HOLD exists, stays.
AGP="0c1d2e3f-0000-4000-8000-00000000a6f4"
mkdir -p "$T/agy-bin"
printf '#!/bin/sh\n"%s" hook agy\nwhile [ -n "${AGY_HOLD:-}" ] && [ -e "$AGY_HOLD" ]; do sleep 0.1; done\nexit 0\n' \
  "$(readlink -f "$DISP")" >"$T/agy-bin/agy"
chmod +x "$T/agy-bin/agy"
agp() { # agp <session> <now> <event> [fields…]: an event sent by a process named agy
  printf '{"conversationId":"%s","cwd":"%s","hookEventName":"%s","lastUserInput":"Собери релиз"%s}' \
    "$1" "$T/site-31" "$3" "${4:+,$4}" |
    env DISP_NOW="$2" AGY_HOLD="${AGY_HOLD:-}" DISP_PANE_LABEL="${AGY_LABELS:-}" PATH="${AGY_PATH:-$PATH}" \
      ZELLIJ=0 ZELLIJ_SESSION_NAME="${AGY_ZELLIJ:-main}" ZELLIJ_PANE_ID="${AGY_PANE:-6}" "$T/agy-bin/agy"
}
agp "$AGP" 31000 PreInvocation
agp "$AGP" 31010 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":true'
if [ -r /proc/self/stat ]; then
  check "agy: хук запомнил процесс agy" "true" "$(field "agy-$AGP" '.process.pid > 0')"
  # No panel has swept since the exit: ok --ended closes the session itself.
  "$DISP" ok --ended >/dev/null
  check "agy: ok --ended сам закрывает вышедшую сессию и убирает её" "true/true/done/process_gone" \
    "$(field "agy-$AGP" '"\(.ended)/\(.accepted)/\(.status)/\(.end_reason)"')"
  # A result accepted while agy still runs: the session is closed after the exit all the same.
  AGQ="0c1d2e3f-0000-4000-8000-00000000a6f5"
  touch "$T/agy-hold"
  AGY_HOLD="$T/agy-hold" agp "$AGQ" 31100 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":true' &
  hold=$!
  for _ in $(seq 50); do [ "$(field "agy-$AGQ" .status)" = done ] && break; sleep 0.1; done
  "$DISP" ok "$AGQ" >/dev/null
  check "agy: принята, пока agy работает, — не закрыта" "true/false" "$(field "agy-$AGQ" '"\(.accepted)/\(.ended)"')"
  rm -f "$T/agy-hold"
  wait "$hold"
  "$DISP" ls -a >/dev/null
  check "agy: после выхода принятая сессия закрыта и остаётся принятой" "true/true/process_gone" \
    "$(field "agy-$AGQ" '"\(.accepted)/\(.ended)/\(.end_reason)"')"
  # A turn held for background work ends by the sweep while agy still runs: the process
  # stays known, so the session is closed once agy exits.
  AGW="0c1d2e3f-0000-4000-8000-00000000a6f9"
  agp "$AGW" 31300 PreInvocation
  touch "$T/agy-hold"
  AGY_HOLD="$T/agy-hold" agp "$AGW" 31301 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":false' &
  hold=$!
  for _ in $(seq 50); do [ "$(field "agy-$AGW" .awaiting)" = 31301 ] && break; sleep 0.1; done
  DISP_NOW=31500 DISP_STALE_MIN=1 "$DISP" ls >/dev/null
  check "agy: ожидание окончено сверкой, процесс agy по-прежнему известен" "done/false/true" \
    "$(field "agy-$AGW" '"\(.status)/\(.ended)/\(.process.pid > 0)"')"
  rm -f "$T/agy-hold"
  wait "$hold"
  "$DISP" ok --ended >/dev/null
  check "agy: после выхода такая сессия закрыта и убрана" "true/true" "$(field "agy-$AGW" '"\(.ended)/\(.accepted)"')"
  # Pane labels: the hook labels the pane of agy as it does for any agent. A session whose
  # agy has exited is closed late, and its label stays: by then the pane may belong to
  # another session or carry a title set by hand. `disp name` and `disp label` close such
  # a session first, so that they do not put its title on a pane it has left.
  ZJ="$T/labelzj"
  mkdir -p "$ZJ"
  cat >"$ZJ/zellij" <<EOF
#!/bin/sh
echo "\$*" >>"$ZJ/calls"
shift 3
case "\$1" in
  rename-pane) printf '%s' "\$4" >"$ZJ/pane-\${3#terminal_}" ;;
  undo-rename-pane) rm -f "$ZJ/pane-\${3#terminal_}" ;;
esac
EOF
  chmod +x "$ZJ/zellij"
  labels() { env DISP_PANE_LABEL=1 PATH="$ZJ:$PATH" "$DISP" "$@" >/dev/null; }
  calls() { grep -c -- "$1" "$ZJ/calls" 2>/dev/null || true; }
  AGR="0c1d2e3f-0000-4000-8000-00000000a6f6" AGS="0c1d2e3f-0000-4000-8000-00000000a6f7"
  AGX="0c1d2e3f-0000-4000-8000-00000000a6fa" AGN="0c1d2e3f-0000-4000-8000-00000000a6fb"
  AGY_PANE=9 AGY_LABELS=1 AGY_PATH="$ZJ:$PATH" agp "$AGR" 31200 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":true'
  settle
  check "agy: хук подписал панель" "true" "$([ -s "$ZJ/pane-9" ] && echo true)"
  labels name "$AGR" "Старая работа"
  check "agy: name сначала закрывает вышедшую сессию, название записано, панель не переименована" \
    "true/Старая работа/0" \
    "$(field "agy-$AGR" .ended)/$(field "agy-$AGR" .title)/$(calls 'terminal_9 #9 Старая работа')"
  touch "$T/agy-hold" "$T/agy-hold2"
  AGY_PANE=9 AGY_HOLD="$T/agy-hold" agp "$AGS" 31210 PreInvocation &
  hold=$!
  # Pane 11: a session named while it runs exits, and a new one starts in that pane.
  AGY_PANE=11 AGY_HOLD="$T/agy-hold2" agp "$AGX" 31220 PreInvocation &
  held=$!
  for _ in $(seq 50); do [ "$(field "agy-$AGX" .status)" = working ] && break; sleep 0.1; done
  "$DISP" name "$AGX" "Закрытая работа" >/dev/null
  rm -f "$T/agy-hold2"
  wait "$held"
  AGY_PANE=11 AGY_LABELS=1 AGY_PATH="$ZJ:$PATH" AGY_HOLD="$T/agy-hold" agp "$AGN" 31230 PreInvocation &
  newer=$!
  for _ in $(seq 50); do
    [ "$(field "agy-$AGS" .status)/$(field "agy-$AGN" .status)" = working/working ] && break
    sleep 0.1
  done
  settle
  labels label
  check "agy: label сначала закрывает вышедшую сессию и её название на панель не ставит" "true/0/false" \
    "$(field "agy-$AGX" .ended)/$(calls 'terminal_11 #11 Закрытая работа')/$(field "agy-$AGN" .ended)"
  labels ls
  settle
  check "agy: закрытая сессия подпись панели не снимает" "0/0" \
    "$(calls 'undo-rename-pane -p terminal_9$')/$(calls 'undo-rename-pane -p terminal_11$')"
  check "agy: живые сессии в тех же панелях не закрыты" "false/false" \
    "$(field "agy-$AGS" .ended)/$(field "agy-$AGN" .ended)"
  # With the lock of the state held elsewhere, an exited session cannot be closed first.
  # Its pane is still not labelled: its agy is looked at right before the pane is touched.
  if command -v flock >/dev/null; then
    AGZ="0c1d2e3f-0000-4000-8000-00000000a6fc"
    AGY_PANE=12 agp "$AGZ" 31240 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":true'
    flock "$DISP_STATE_DIR/lock" sleep 7 &
    locker=$!
    sleep 0.2
    labels label
    labels name "$AGZ" "Архив"
    check "agy: блокировка занята — сессия не закрыта, название записано, панель не тронута" \
      "false/Архив/0" \
      "$(field "agy-$AGZ" .ended)/$(field "agy-$AGZ" .title)/$(calls 'rename-pane -p terminal_12 ')"
    wait "$locker"
  fi
  # An untitled session whose agy exits while `disp label` works on its pane: the title
  # then shown in that pane belongs to what came next, and is not saved on the session.
  # The stub lets that agy go on the undo of its pane and lists the title of a new program.
  ZK="$T/labelzk"
  mkdir -p "$ZK"
  cat >"$ZK/zellij" <<EOF
#!/bin/sh
echo "\$*" >>"$ZK/calls"
case "\$*" in
  *"undo-rename-pane -p terminal_13") rm -f "$T/agy-hold3"; sleep 0.5 ;;
  *list-panes*) printf '[{"id":13,"title":"Notes from new editor"}]' ;;
esac
EOF
  chmod +x "$ZK/zellij"
  AGK="0c1d2e3f-0000-4000-8000-00000000a6fd"
  touch "$T/agy-hold3"
  AGY_PANE=13 AGY_HOLD="$T/agy-hold3" agp "$AGK" 31250 SessionStart &
  going=$!
  for _ in $(seq 50); do [ "$(field "agy-$AGK" .status)" = idle ] && break; sleep 0.1; done
  env DISP_PANE_LABEL=1 PATH="$ZK:$PATH" "$DISP" label >/dev/null
  rm -f "$T/agy-hold3"
  wait "$going"
  check "agy: вышла, пока label работал, — название из её панели не записано, панель не подписана" \
    "/0" "$(field "agy-$AGK" '.title // ""')/$(grep -c 'rename-pane -p terminal_13 ' "$ZK/calls" || true)"
  rm -f "$T/agy-hold"
  wait "$hold" "$newer"
  # agy tells its hooks nothing of a question it asks, so the sweep reads its pane: a
  # question with numbered answers, one of them selected, at the bottom makes the session
  # wait. `disp yes` reads the pane itself and answers only a question it sees there.
  ZQ="$T/screenzj"
  mkdir -p "$ZQ"
  cat >"$ZQ/zellij" <<EOF
#!/bin/sh
echo "\$*" >>"$ZQ/calls"
case "\$*" in
  *"--session hung "*) sleep 5 ;;
  *"dump-screen -p terminal_14")
    # A hook that waited too long for the lock writes without it: \$ZQ/race runs while
    # the pane is read by someone who holds the lock.
    if [ -f "$ZQ/race" ] && ! flock -n "$DISP_STATE_DIR/lock" true; then
      sh "$ZQ/race"
      rm -f "$ZQ/race"
    fi
    cat "$ZQ/screen" ;;
  *"dump-screen -p terminal_15") cat "$ZQ/screen15" ;;
  *"--session spare "*"dump-screen -p terminal_3") cat "$ZQ/spare" ;;
  *"--session spare action list-panes -j") cat "$ZQ/spare-panes" ;;
  *list-sessions*) echo main ;;
esac
EOF
  chmod +x "$ZQ/zellij"
  sweep() { env PATH="$ZQ:$PATH" "$DISP" "${@:-ls}" >/dev/null 2>&1; }
  enters() { grep -c 'write -p terminal_14 13' "$ZQ/calls" 2>/dev/null || true; }
  asks() { printf '%s\n> 1. Yes\n  2. No\n\n  ↑/↓ Navigate\nesc to cancel\n' "$1" >"$ZQ/screen"; }
  calm() { printf 'Running the tests\n\n> %s\n' "${1:-}" >"$ZQ/screen"; }
  waits_for() { for _ in $(seq 50); do [ "$(field "agy-$1" .status)" = "$2" ] && break; sleep 0.1; done; }
  AGW="0c1d2e3f-0000-4000-8000-00000000a6fe"
  calm
  touch "$T/agy-hold4"
  AGY_PANE=14 AGY_HOLD="$T/agy-hold4" agp "$AGW" 31260 PreInvocation &
  asking=$!
  waits_for "$AGW" working
  printf 'Found two issues:\n1. The cache leaks\n2. The lock is held too long\n' >"$ZQ/screen"
  sweep
  check "agy: нумерованный список в ответе — не вопрос" "working" "$(field "agy-$AGW" .status)"
  asks "Allow creation of this file?"
  if command -v flock >/dev/null; then
    flock "$DISP_STATE_DIR/lock" sleep 5 &
    locker=$!
    sleep 0.2
    sweep
    check "agy: блокировка занята — увиденное ждёт следующей сверки" "working" "$(field "agy-$AGW" .status)"
    busy=$(env PATH="$ZQ:$PATH" "$DISP" yes "$AGW" 2>&1)
    check "agy: блокировка занята — disp yes не нажимает Enter" "0" "$(enters)"
    has "agy: блокировка занята — disp yes говорит, что список занят" "список занят" "$busy"
    wait "$locker"
  fi
  asked_before=$(grep -c '✋' "$NOTES" 2>/dev/null || true)
  sweep
  sweep
  check "agy: вопрос с вариантами на экране — ждёт, вопрос в строке, уведомление одно" \
    "waiting/Allow creation of this file?/$((asked_before + 1))/true" \
    "$(field "agy-$AGW" '"\(.status)/\(.detail)"')/$(grep -c '✋' "$NOTES")/$(field "agy-$AGW" '.process.pid > 0')"
  has "agy: в уведомлении вопрос и место" "Antigravity ждёт тебя · Allow creation of this file? · zellij:main#14" \
    "$(grep '✋' "$NOTES" | tail -n 1)"
  asks "Overwrite the existing file?"
  sweep yes "$AGW"
  check "agy: вопрос на экране сменился — disp yes не отвечает вслепую" "0" "$(enters)"
  sweep
  check "agy: новый вопрос в строке и своё уведомление" "Overwrite the existing file?/$((asked_before + 2))" \
    "$(field "agy-$AGW" .detail)/$(grep -c '✋' "$NOTES")"
  if command -v flock >/dev/null; then
    # While the pane is read, the question is closed and the same one is asked anew.
    rec="$DISP_STATE_DIR/sessions/agy-$AGW.json"
    printf 'jq ".question_no += 1" "%s" >"%s.new" && mv "%s.new" "%s"\n' "$rec" "$rec" "$rec" "$rec" >"$ZQ/race"
    raced=$(env PATH="$ZQ:$PATH" "$DISP" yes "$AGW" 2>&1)
    check "agy: запись сменилась, пока читалась панель — Enter не уходит" "0/no race" \
      "$(enters)/$([ -f "$ZQ/race" ] && echo race || echo no race)"
    has "agy: запись сменилась, пока читалась панель — вопрос сменился" "вопрос сменился" "$raced"
    # While the pane is read, another conversation of the same agy registers in it.
    rival="$DISP_STATE_DIR/sessions/agy-rival-a6fe.json"
    printf 'jq ".session_id = \\"rival-a6fe\\" | .question_no = 0 | .question_key = \\"\\" | .status = \\"working\\"" "%s" >"%s"\n' \
      "$rec" "$rival" >"$ZQ/race"
    raced=$(env PATH="$ZQ:$PATH" "$DISP" yes "$AGW" 2>&1)
    check "agy: в панель пришёл другой разговор, пока она читалась — Enter не уходит" "0/no race/working" \
      "$(enters)/$([ -f "$ZQ/race" ] && echo race || echo no race)/$(field agy-rival-a6fe .status)"
    has "agy: в панель пришёл другой разговор — панель показывает не эту сессию" "панель zellij:main#14 сейчас показывает не эту сессию agy" "$raced"
    rm -f "$rival"
  fi
  sweep yes "$AGW"
  check "agy: disp yes нажимает Enter в её панели" "1" "$(enters)"
  calm "a draft"
  DISP_NOW=31280 sweep
  DISP_NOW=31280 sweep
  check "agy: вопроса нет на взглядах в одну секунду — ещё ждёт" "waiting/31280" \
    "$(field "agy-$AGW" '"\(.status)/\(.unseen)"')"
  sweep yes "$AGW"
  check "agy: строка ждёт, а вопроса на экране нет — Enter не уходит в набранный текст" "1" "$(enters)"
  DISP_NOW=31281 sweep
  check "agy: вопроса нет и секундой позже — снова работает" "working//null" \
    "$(field "agy-$AGW" '"\(.status)/\(.detail)/\(.unseen)"')"
  asks "Run the tests?"
  sweep yes "$AGW"
  check "agy: вопрос виден раньше сверки — disp yes отвечает по экрану" "2" "$(enters)"
  # The same question asked again is another request: it gets the next number, so a
  # "yes" chosen for the first one does not answer it.
  sweep
  first=$(field "agy-$AGW" '"\(.question_no)/\(.question_key)"')
  calm
  DISP_NOW=31282 sweep
  DISP_NOW=31283 sweep
  asks "Run the tests?"
  sweep
  check "agy: тот же вопрос снова — тот же ключ, следующий номер" "$((${first%%/*} + 1))/${first#*/}" \
    "$(field "agy-$AGW" '"\(.question_no)/\(.question_key)"')"
  # A question is told by its whole block, the file and its preview too: the same words
  # about another file are another question. Enter goes only with the first answer
  # selected, the one a "yes" means.
  file_asks() { # file_asks <file> [<mark of answer 1> <mark of answer 2> [<preview line>]]
    printf 'Create file\n──────────────────────\n%s\n%s\n\nAllow creation of this file?\n%s 1. Yes, allow creation\n%s 2. No, deny creation\n\n  ↑/↓ Navigate\nesc to cancel\n' \
      "$1" "${4:-    1  +  # Notes}" "${2:->}" "${3:- }" >"$ZQ/screen"
  }
  file_asks docs/review.md
  sweep
  settle
  notes=$(grep -c '✋' "$NOTES")
  check "agy: вопрос о файле — ждёт" "waiting/Allow creation of this file?" "$(field "agy-$AGW" '"\(.status)/\(.detail)"')"
  file_asks config/release.toml
  sweep yes "$AGW"
  check "agy: те же слова о другом файле — disp yes не отвечает до сверки" "2" "$(enters)"
  sweep
  settle
  check "agy: другой файл — в строке то же, уведомление новое" "Allow creation of this file?/$((notes + 1))" \
    "$(field "agy-$AGW" .detail)/$(grep -c '✋' "$NOTES")"
  file_asks config/release.toml " " ">"
  sweep yes "$AGW"
  check "agy: курсор не на первом ответе — disp yes не нажимает Enter" "2" "$(enters)"
  sweep
  settle
  check "agy: курсор передвинут — тот же вопрос, без уведомления" "$((notes + 1))" "$(grep -c '✋' "$NOTES")"
  file_asks config/release.toml
  sweep yes "$AGW"
  check "agy: показанный вопрос на экране — Enter" "3" "$(enters)"
  # Spaces inside a line can change what is done, as the indent of a line in a diff does.
  file_asks config/release.toml ">" " " "    1  +      # Notes"
  sweep yes "$AGW"
  check "agy: отступ строки в превью сменился — disp yes не отвечает до сверки" "3" "$(enters)"
  calm
  DISP_NOW=31286 sweep
  DISP_NOW=31287 sweep
  # Ctrl+Z: a stopped agy leaves the pane to a new conversation, and its question is not
  # the stopped one's.
  calm
  AGV="0c1d2e3f-0000-4000-8000-00000000a6ff"
  stopped=$(field "agy-$AGW" .process.pid)
  kill -STOP "$stopped"
  touch "$T/agy-hold5"
  AGY_PANE=14 AGY_HOLD="$T/agy-hold5" agp "$AGV" 31290 PreInvocation &
  front=$!
  waits_for "$AGV" working
  asks "Delete the cache?"
  sweep
  check "agy: в панели вопрос новой сессии — ждёт она, остановленная работает" "waiting/working" \
    "$(field "agy-$AGV" .status)/$(field "agy-$AGW" .status)"
  sweep yes "$AGW"
  check "agy: disp yes для остановленной сессии не нажимает Enter" "3" "$(enters)"
  kill -CONT "$stopped"
  # A menu in the pane of a session that is done is one you opened: no "yes" for it.
  AGI="0c1d2e3f-0000-4000-8000-00000000a700"
  touch "$T/agy-hold7"
  AGY_PANE=15 AGY_HOLD="$T/agy-hold7" agp "$AGI" 31295 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":true' &
  resting=$!
  waits_for "$AGI" done
  printf 'Select a model\n> 1. Gemini 4 Carbon\n  2. Gemini 4 Flash\n' >"$ZQ/screen15"
  sweep yes "$AGI"
  sweep
  check "agy: законченная сессия и меню в панели — ни Enter, ни ожидания" "0/done" \
    "$(grep -c 'write -p terminal_15 13' "$ZQ/calls")/$(field "agy-$AGI" .status)"
  # The panes of a sweep are read at once, by one deadline: a zellij that does not answer
  # costs the sweep that time once, the panes of another zellij are read all the same, and
  # a turn whose pane was not read in time is not taken to be silent.
  touch "$T/agy-hold6"
  AGY_ZELLIJ=hung AGY_PANE=1 AGY_HOLD="$T/agy-hold6" agp "0c1d2e3f-0000-4000-8000-00000000a701" 31300 PreInvocation &
  hung1=$!
  AGY_ZELLIJ=hung AGY_PANE=2 AGY_HOLD="$T/agy-hold6" agp "0c1d2e3f-0000-4000-8000-00000000a702" 31301 Stop '"terminationReason":"NO_TOOL_CALL","fullyIdle":false' &
  hung2=$!
  AGY_ZELLIJ=spare AGY_PANE=3 AGY_HOLD="$T/agy-hold6" agp "0c1d2e3f-0000-4000-8000-00000000a703" 31300 PreInvocation &
  spare=$!
  waits_for "0c1d2e3f-0000-4000-8000-00000000a701" working
  for _ in $(seq 50); do [ "$(field "agy-0c1d2e3f-0000-4000-8000-00000000a702" .awaiting)" = 31301 ] && break; sleep 0.1; done
  waits_for "0c1d2e3f-0000-4000-8000-00000000a703" working
  printf 'Allow this command?\n> 1. Yes\n  2. No\n' >"$ZQ/spare"
  # What the programs report is read at the same time: a request of Codex answered in a
  # pane of the other zellij is taken as answered all the same.
  CSP="019a0000-0000-7000-8000-0000000c0def"
  DISP_NOW=31400 ev codex "{\"session_id\":\"$CSP\",\"cwd\":\"$T/site-31\",\"hook_event_name\":\"PermissionRequest\",\"tool_name\":\"Bash\"}" \
    ZELLIJ=0 ZELLIJ_SESSION_NAME=spare ZELLIJ_PANE_ID=4
  printf '[{"id":4,"is_plugin":false,"program_status":[{"id":null,"state":"Working","app":"codex","updated_ms":31450000}]}]' >"$ZQ/spare-panes"
  started=$(date +%s%N)
  DISP_NOW=31500 DISP_STALE_MIN=1 sweep
  took=$((($(date +%s%N) - started) / 1000000))
  check "agy: zellij не отвечает — сверка ждёт его один раз, панель другого прочитана, ход не окончен" \
    "true/waiting/working" \
    "$([ "$took" -lt 3500 ] && echo true)/$(field "agy-0c1d2e3f-0000-4000-8000-00000000a703" .status)/$(field "agy-0c1d2e3f-0000-4000-8000-00000000a702" .status)"
  check "и запрос Codex в панели другого zellij закрыт по его сообщению" "working/0" \
    "$(field "codex-$CSP" '"\(.status)/\(.asks | length)"')"
  DISP_NOW=31500 DISP_STALE_MIN=1 "$DISP" ls >/dev/null
  check "agy: zellij нет вовсе — молчащий ход окончен" "done" "$(field "agy-0c1d2e3f-0000-4000-8000-00000000a702" .status)"
  rm -f "$T/agy-hold4" "$T/agy-hold5" "$T/agy-hold6" "$T/agy-hold7"
  wait "$asking" "$front" "$resting" "$hung1" "$hung2" "$spare"
else
  # Without /proc (macOS) the process is not known, and the session stays open.
  check "agy: без /proc процесс не запоминается" "null" "$(field "agy-$AGP" .process)"
  "$DISP" ok --ended >/dev/null
  check "agy: без /proc сессия не закрывается сама" "false/false" "$(field "agy-$AGP" '"\(.ended)/\(.accepted)"')"
fi
AH="$T/agy-conf/hooks.json"
mkdir -p "$T/agy-conf"
printf '{"lint":{"PreToolUse":[{"matcher":"run_command","hooks":[{"command":"./lint.sh"}]}]}}\n' >"$AH"
DISP_AGY_HOOKS="$AH" "$DISP" install agy >/dev/null
check "install agy: свой блок рядом с чужим, без PreToolUse" "disp,lint/5/null" \
  "$(jq -r '"\(keys | join(","))/\(.disp | length)/\(.disp.PreToolUse)"' "$AH")"
has "install agy: команда всегда успешна и молчит" "hook agy >/dev/null 2>&1 || true" "$(jq -r '.disp.Stop[0].command' "$AH")"
has "install antigravity = install agy: менять нечего" "изменений нет" "$(DISP_AGY_HOOKS="$AH" "$DISP" install antigravity)"
# A hook the user named "disp" for something else is not ours to rewrite.
AF="$T/agy-conf/foreign.json"
printf '{"disp":{"PreToolUse":[{"matcher":"*","hooks":[{"command":"./check.sh"}]}]}}\n' >"$AF"
out="$(DISP_AGY_HOOKS="$AF" "$DISP" install agy 2>&1)"
check "install agy: чужой хук с именем disp не тронут, код 1" "1/./check.sh" \
  "$(DISP_AGY_HOOKS="$AF" "$DISP" install agy >/dev/null 2>&1; echo $?)/$(jq -r '.disp.PreToolUse[0].hooks[0].command' "$AF")"
has "install agy: объясняет, что делать" "уже есть хук с именем «disp»" "$out"

echo "== 19. disp say: сообщение агенту, закончившему ход"
# The postman wakes an agent by typing a fixed sentence into its pane. The stand-in
# zellij lists the sessions, the panes and the clients from files, records what it is
# asked, and runs a one-shot script of the test at a chosen step (on-sessions,
# on-panes, on-paste, on-write) to play what happens meanwhile. What a pane takes in
# goes to its file input-<pane>: an Enter ends the line.
SZ="$T/sayzj"
mkdir -p "$SZ"
cat >"$SZ/zellij" <<EOF
#!/bin/sh
echo "\$*" >>"$SZ/calls"
once() { [ -x "$SZ/\$1" ] && { mv "$SZ/\$1" "$SZ/\$1.ran"; "$SZ/\$1.ran"; }; }
if [ "\$1" = list-sessions ]; then
  once on-sessions
  [ -f "$SZ/sessions" ] && exec cat "$SZ/sessions"
  exit 1
fi
case "\$4" in
  list-panes) once on-panes; cat "$SZ/panes.json" ;;
  list-clients) [ -f "$SZ/clients" ] && cat "$SZ/clients" || exit 1 ;;
  paste)
    printf '%s' "\$8" >>"$SZ/input-\${6#terminal_}"
    once on-paste
    [ -f "$SZ/paste-fails" ] && exit 1 ;;
  write)
    [ -f "$SZ/write-fails" ] && exit 1
    echo >>"$SZ/input-\${6#terminal_}"
    once on-write ;;
esac
exit 0
EOF
chmod +x "$SZ/zellij"
echo main >"$SZ/sessions"
panes_run() { # panes_run <command in pane 31> [<state the program reports>]
  local status='[]'
  [ -n "${2:-}" ] && status="[{\"id\":null,\"state\":\"$2\",\"app\":\"claude-code\",\"updated_ms\":33000000}]"
  printf '[{"id":31,"is_plugin":false,"exited":false,"pane_command":"%s","program_status":%s},{"id":7,"is_plugin":false,"pane_command":"zsh"}]' \
    "$1" "$status" >"$SZ/panes.json"
}
focus_on() { printf 'CLIENT_ID  ZELLIJ_PANE_ID RUNNING_COMMAND\n1          terminal_%s     x\n' "$1" >"$SZ/clients"; }
said() { said_out="$(env PATH="$SZ:$PATH" "$DISP" say "$@" 2>&1)"; said_rc=$?; }
typed() { cat "$SZ/calls" 2>/dev/null | grep -c "paste -p terminal_$1"; }
entered() { cat "$SZ/calls" 2>/dev/null | grep -c "write -p terminal_$1 13"; }
on() { # on <step> <shell command>: run the command once, when zellij is asked for <step>
  printf '#!/bin/sh\n%s\n' "$2" >"$SZ/on-$1"
  chmod +x "$SZ/on-$1"
}
SY="0c1d2e3f-0000-4000-8000-00000000d501"
SYZ=(ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=31)
sy() { DISP_NOW="$1" ev claude "{\"session_id\":\"$SY\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"$2\"${3:+,$3}}" "${SYZ[@]}"; }
# The hook as a script for the stand-in zellij, with the environment of the test.
sy_hook() { # sy_hook <DISP_NOW> <event> [<session>]: the line that runs that hook, of session SY unless told otherwise
  printf "printf '%%s' '{\"session_id\":\"%s\",\"cwd\":\"%s\",\"hook_event_name\":\"%s\"}' | env DISP_STATE_DIR='%s' DISP_CONFIG='%s' DISP_DESKTOP=0 DISP_NOTIFY_CMD='%s' DISP_NOW=%s %s '%s' hook claude" \
    "${3:-$SY}" "$T/nbx-142" "$2" "$DISP_STATE_DIR" "$DISP_CONFIG" "$DISP_NOTIFY_CMD" "$1" "${SYZ[*]}" "$DISP"
}
MSG="Review r2 of PR #46 is in /w/_docs/tasks/x/pr-46-r2-review.md. Answer it."
panes_run "claude --resume"
focus_on 7
sy 33000 UserPromptSubmit '"prompt":"Сделай ревью"'
said "$SY" "$MSG"
check "say: агент работает — не печатает, код 4" "4/0" "$said_rc/$(typed 31)"
has "say: говорит, что агент не закончил ход" "не закончил ход" "$said_out"
sy 33010 Stop
said "$SY" "$MSG"
check "say: ход окончен, панель не в фокусе — текст и Enter, код 0" "0/1/1" \
  "$said_rc/$(typed 31)/$(entered 31)"
check "say: сначала текст, потом Enter" "paste/write" \
  "$(grep -o -E '(paste|write) -p terminal_31' "$SZ/calls" | cut -d' ' -f1 | paste -sd/)"
has "say: текст вставлен целиком одним аргументом после --" "paste -p terminal_31 -- $MSG" "$(cat "$SZ/calls")"
check "say: статус сессии не меняется" "done" "$(field "claude-$SY" .status)"
# A text that begins with a hyphen is the text, not an option of zellij.
said "$SY" "--help"
check "say: текст с дефиса — текст, а не ключ zellij" "0/1" \
  "$said_rc/$(grep -c -- 'paste -p terminal_31 -- --help' "$SZ/calls")"
focus_on 31
said "$SY" "$MSG"
check "say: панель в фокусе клиента — не печатает, код 3" "3/2" "$said_rc/$(typed 31)"
has "say: говорит про фокус" "в фокусе" "$said_out"
rm -f "$SZ/clients"
said "$SY" "$MSG"
check "say: zellij не перечислил клиентов — не печатает, код 4" "4/2" "$said_rc/$(typed 31)"
focus_on 7
panes_run "claude --resume" working
said "$SY" "$MSG"
check "say: агент сам сообщает, что работает, — код 4" "4/2" "$said_rc/$(typed 31)"
panes_run "/usr/bin/zsh"
said "$SY" "$MSG"
check "say: в панели уже шелл, а не агент, — код 1" "1/2" "$said_rc/$(typed 31)"
has "say: называет, что в панели" "«/usr/bin/zsh»" "$said_out"
# An editor with a file named after the agent is not the agent.
panes_run "vim /work/claude"
said "$SY" "$MSG"
check "say: редактор с файлом по имени агента — код 1" "1/2" "$said_rc/$(typed 31)"
# The command of the pane has exited, and zellij holds the pane: Enter would start the
# command anew. What the pane was started with tells nothing of what runs there now.
printf '[{"id":31,"is_plugin":false,"exited":true,"pane_command":null,"terminal_command":"claude"}]' >"$SZ/panes.json"
said "$SY" "$MSG"
check "say: команда панели завершилась, панель удержана — код 1" "1/2" "$said_rc/$(typed 31)"
has "say: говорит, что программа завершилась" "завершилась" "$said_out"
# A zellij that does not tell what runs in front of the pane: its launch command is no
# sign either.
printf '[{"id":31,"is_plugin":false,"exited":false,"pane_command":null,"terminal_command":"claude"}]' >"$SZ/panes.json"
said "$SY" "$MSG"
check "say: zellij не говорит, что в панели, — код 1" "1/2" "$said_rc/$(typed 31)"
# A module that node loads first is not the program node runs.
panes_run "node --require /work/claude /work/viewer.js"
said "$SY" "$MSG"
check "say: node с модулем по имени агента — код 1" "1/2" "$said_rc/$(typed 31)"
# An agent started through node is its script.
panes_run "node /home/u/.npm-global/bin/claude" done
said "$SY" "$MSG"
check "say: агент через node — текст ушёл" "0/3/3" "$said_rc/$(typed 31)/$(entered 31)"
said "$SY" "$(printf 'one\ntwo')"
check "say: перевод строки в тексте — код 2" "2/3" "$said_rc/$(typed 31)"
said "$SY" "$(printf 'up \033[A')"
check "say: управляющий символ в тексте — код 2" "2/3" "$said_rc/$(typed 31)"
said "$SY"
check "say: без текста — код 2" "2" "$said_rc"
# zellij that does not answer is "not now"; a list of its sessions without this one is
# "impossible".
rm -f "$SZ/sessions"
said "$SY" "$MSG"
check "say: zellij не перечислил сессии — код 4" "4/3" "$said_rc/$(typed 31)"
echo other >"$SZ/sessions"
said "$SY" "$MSG"
check "say: сессии zellij нет в списке — код 1" "1/3" "$said_rc/$(typed 31)"
echo main >"$SZ/sessions"
if command -v flock >/dev/null; then
  # disp say waits three seconds for the lock.
  flock "$DISP_STATE_DIR/lock" sleep 4 &
  locker=$!
  sleep 0.2
  said "$SY" "$MSG"
  check "say: список занят — не печатает, код 4" "4/3" "$said_rc/$(typed 31)"
  has "say: говорит, что список занят" "список занят" "$said_out"
  wait "$locker"
fi
# A prompt submitted while zellij is looked up, before the lock: the record changed,
# and nothing is typed.
on sessions "$(sy_hook 33020 UserPromptSubmit)"
said "$SY" "$MSG"
check "say: новый ход начался, пока искалась сессия zellij, — код 4" "4/3/working" \
  "$said_rc/$(typed 31)/$(field "claude-$SY" .status)"
has "say: говорит, что сессия изменилась" "сессия изменилась" "$said_out"
sy 33030 Stop
# A prompt submitted while the panes are read under the lock: its hook waits for the
# lock, the reading runs out of its second, and nothing is typed. The hook writes once
# it stops waiting.
on panes "$(sy_hook 33040 UserPromptSubmit)"
said "$SY" "$MSG"
check "say: хук ждёт блокировку, пока читаются панели, — код 4" "4/3" "$said_rc/$(typed 31)"
for _ in $(seq 50); do [ "$(field "claude-$SY" .status)" = working ] && break; sleep 0.1; done
check "say: и ход после этого начат" "working" "$(field "claude-$SY" .status)"
sy 33050 Stop
# A zellij that is slow under the lock is not waited for: a hook would stop waiting
# for the lock and write without it.
on panes "sleep 1.5"
said "$SY" "$MSG"
check "say: zellij медлит под блокировкой — код 4" "4/3" "$said_rc/$(typed 31)"
# A prompt submitted while the text is pasted: its hook gets the lock before the Enter,
# and there is no Enter.
on paste "( $(sy_hook 33052 UserPromptSubmit) ) >/dev/null 2>&1 &"
said "$SY" "$MSG"
check "say: новый ход начался во время вставки — Enter не нажат, код 5" "5/4/3/working" \
  "$said_rc/$(typed 31)/$(entered 31)/$(field "claude-$SY" .status)"
has "say: говорит, что сессия изменилась и текст ждёт" "сессия изменилась, пока её проверяли; текст ждёт" "$said_out"
sy 33054 Stop
# The pane comes into focus while the text is pasted: no Enter. The text waits in the
# prompt, and the exit code says so.
on paste "printf 'CLIENT_ID  ZELLIJ_PANE_ID RUNNING_COMMAND\n1          terminal_31     x\n' >'$SZ/clients'"
said "$SY" "$MSG"
check "say: панель в фокусе после вставки — Enter не нажат, код 5" "5/5/3" \
  "$said_rc/$(typed 31)/$(entered 31)"
has "say: говорит, что текст ждёт в строке ввода" "текст ждёт в строке ввода" "$said_out"
focus_on 7
# zellij fails the Enter after the text: not "impossible", but "typed, not sent".
touch "$SZ/write-fails"
said "$SY" "$MSG"
check "say: Enter не подтверждён — код 5" "5/6" "$said_rc/$(typed 31)"
has "say: говорит, что Enter не подтверждён" "не подтвердил Enter" "$said_out"
rm -f "$SZ/write-fails"
said "$SY" "$MSG"
check "say: снова можно — текст ушёл" "0/7/5" "$said_rc/$(typed 31)/$(entered 31)"
# From here on each case counts its own calls.
again() { : >"$SZ/calls"; said "$SY" "$MSG"; }
again
check "say: перед вставкой и перед Enter всё проверено заново, фокус — последним" \
  "list-panes list-clients paste list-panes list-clients write" \
  "$(grep -v list-sessions "$SZ/calls" | cut -d' ' -f4 | paste -sd' ')"
# zellij fails the paste, perhaps after the text has reached the pane: not "impossible",
# and no Enter.
touch "$SZ/paste-fails"
again
check "say: вставка не подтверждена — код 5, Enter не нажат" "5/1/0" "$said_rc/$(typed 31)/$(entered 31)"
has "say: говорит, что текст мог остаться в строке ввода" "может ждать в строке ввода" "$said_out"
rm -f "$SZ/paste-fails"
# The pane changes while the text is pasted, with the focus and the record as they were:
# another program in front, its command exited, the agent asks something.
panes_run "vim /work/claude"; mv "$SZ/panes.json" "$SZ/panes.vim"
printf '[{"id":31,"is_plugin":false,"exited":false,"is_held":true,"pane_command":"claude"}]' >"$SZ/panes.held"
panes_run "claude --resume" Blocked; mv "$SZ/panes.json" "$SZ/panes.blocked"
for change in vim held blocked; do
  panes_run "claude --resume" Done
  on paste "cp '$SZ/panes.$change' '$SZ/panes.json'"
  again
  check "say: панель сменилась во время вставки ($change) — Enter не нажат, код 5" "5/1/0" \
    "$said_rc/$(typed 31)/$(entered 31)"
done
has "say: говорит, что агент ждёт ответа" "агент сообщает, что он blocked; текст ждёт" "$said_out"
panes_run "claude --resume" Done
# A hook of another session that comes meanwhile is let through, and does not stop the
# Enter.
SO="0c1d2e3f-0000-4000-8000-00000000d504"
on paste "( $(sy_hook 33055 UserPromptSubmit "$SO" | sed 's/ZELLIJ_PANE_ID=31/ZELLIJ_PANE_ID=7/') ) >/dev/null 2>&1 &"
again
check "say: хук другой сессии во время вставки не мешает" "0/1/1/working" \
  "$said_rc/$(typed 31)/$(entered 31)/$(field "claude-$SO" .status)"
# Before any hook there is no state directory: a command says what it did not find, at
# once, and does not take that for a lock.
first_out="$(DISP_STATE_DIR="$T/no-state-yet" "$DISP" ok nothing 2>&1)"
check "первая команда до всех хуков: такой сессии нет" "1/Ничего не найдено под: nothing" "$?/$first_out"
# Two messages at once for one pane: the second is refused while the first is typed, so
# that they do not become one prompt, and goes through later. A message for another pane
# is not held up.
SP="0c1d2e3f-0000-4000-8000-00000000d505"
DISP_NOW=33055 ev claude "{\"session_id\":\"$SP\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"Stop\"}" \
  ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=32
printf '[{"id":31,"is_plugin":false,"pane_command":"claude"},{"id":32,"is_plugin":false,"pane_command":"claude"}]' \
  >"$SZ/panes.json"
say_aside() { # say_aside <session> <text> <name>: the line that says it at the same time, its exit code in rc-<name>
  printf "( '%s' say %s '%s' >/dev/null 2>&1; echo \$? >'%s/rc-%s.new'; mv '%s/rc-%s.new' '%s/rc-%s' ) >/dev/null 2>&1 &" \
    "$DISP" "$1" "$2" "$SZ" "$3" "$SZ" "$3" "$SZ" "$3"
}
rc_of() { # rc_of <name>: the exit code of that call once it is over
  for _ in $(seq 100); do [ -f "$SZ/rc-$1" ] && break; sleep 0.1; done
  cat "$SZ/rc-$1"
}
rm -f "$SZ"/input-*
on paste "$(say_aside "$SY" "Review B." same)
$(say_aside "$SP" "Review C." other)"
said "$SY" "Review A."
check "say: два сообщения в одну панель сразу — второму код 4, в другую панель — 0" "0/4/0" \
  "$said_rc/$(rc_of same)/$(rc_of other)"
check "say: в панель ушло только первое, отдельной строкой" "Review A." "$(cat "$SZ/input-31")"
check "say: и в другую панель — своё" "Review C." "$(cat "$SZ/input-32")"
said "$SY" "Review B."
check "say: второе ушло следом своей строкой" "0/Review A.|Review B." "$said_rc/$(paste -sd'|' "$SZ/input-31")"
# Panes with the same number in two zellij sessions whose names are alike are different
# panes: neither is held up by the other.
SA="0c1d2e3f-0000-4000-8000-00000000d506"
SB="0c1d2e3f-0000-4000-8000-00000000d507"
for alike in "$SA r4+build" "$SB r4_build"; do
  DISP_NOW=33055 ev claude "{\"session_id\":\"${alike% *}\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"Stop\"}" \
    ZELLIJ=0 ZELLIJ_SESSION_NAME="${alike#* }" ZELLIJ_PANE_ID=31
done
printf 'main\nr4+build\nr4_build\n' >"$SZ/sessions"
on paste "$(say_aside "$SB" "Review B." alike)"
: >"$SZ/calls"
said "$SA" "Review A."
check "say: панели с одним номером в сессиях r4+build и r4_build друг другу не мешают" "0/0/1/1" \
  "$said_rc/$(rc_of alike)/$(grep -cF -- "r4+build action paste" "$SZ/calls")/$(grep -cF -- "r4_build action paste" "$SZ/calls")"
echo main >"$SZ/sessions"
rm -f "$SZ"/input-*
# The agent takes a moment to tell that its turn began. A message right after the first
# must not find the session still done.
on write "( sleep 0.5; $(sy_hook 33055 UserPromptSubmit) ) >/dev/null 2>&1 &"
said "$SY" "Review D."
check "say: вернулся, когда агент начал ход" "0/working" "$said_rc/$(field "claude-$SY" .status)"
said "$SY" "Review E."
check "say: сообщение сразу следом — код 4" "4/Review D." "$said_rc/$(tail -n 1 "$SZ/input-31")"
sy 33055 Stop
panes_run "claude --resume" Done
if command -v flock >/dev/null; then
  # A writer that waits for the lock may be about to write without it: nothing is typed
  # while one waits, though the lock itself is free.
  # It shows that by a shared lock on the directory of the records. Files of other
  # people in the state directory are none of disp's business, whatever their names.
  echo "mine" >"$DISP_STATE_DIR/waiting.notes"
  echo "mine" >"$DISP_STATE_DIR/waiting.1.2.3"
  flock -s "$DISP_STATE_DIR/sessions" sleep 4 &
  writer=$!
  sleep 0.2
  again
  check "say: кто-то ждёт блокировку — не печатает, код 4" "4/0/0" "$said_rc/$(typed 31)/$(entered 31)"
  wait "$writer"
  again
  check "say: ждавшего больше нет — текст ушёл" "0/1/1" "$said_rc/$(typed 31)/$(entered 31)"
  check "say: посторонние файлы в каталоге состояния целы" "mine/mine" \
    "$(cat "$DISP_STATE_DIR/waiting.notes")/$(cat "$DISP_STATE_DIR/waiting.1.2.3")"
  rm -f "$DISP_STATE_DIR"/waiting.*
  on paste "flock -s '$DISP_STATE_DIR/sessions' sleep 4 >/dev/null 2>&1 &"
  again
  check "say: кто-то стал ждать блокировку после вставки — Enter не нажат, код 5" "5/1/0" \
    "$said_rc/$(typed 31)/$(entered 31)"
  # A prompt whose hook has spent most of its wait behind another holder when disp say
  # comes, with a zellij slow enough for the rest of that wait to run out.
  flock "$DISP_STATE_DIR/lock" sleep 2.5 &
  locker=$!
  sleep 0.1
  sh -c "$(sy_hook 33056 UserPromptSubmit)" >/dev/null 2>&1 &
  hook=$!
  sleep 0.2
  on panes "sleep 0.8"
  again
  check "say: хук ждал за чужой блокировкой — сначала он, код 4" "4/0/working" \
    "$said_rc/$(typed 31)/$(field "claude-$SY" .status)"
  wait "$locker" "$hook"
  rm -f "$SZ/on-panes"
  sy 33058 Stop
  # A hook that runs while disp is being replaced goes on with the old version, which the
  # new one may not see: the installation is over only when that hook is gone. A hook may
  # call disp by a link with any name, in a directory with a blank in its name.
  SELF="$(readlink -f "$DISP")"
  ROOT="$(dirname "$(readlink -f "$0")")"
  mkdir -p "$T/Application Support"
  ln -s "$SELF" "$T/Application Support/disp"
  ln -s "$SELF" "$T/Application Support/dispatch hooks"
  if command -v make >/dev/null && [ -f "$ROOT/Makefile" ]; then
    flock "$DISP_STATE_DIR/lock" sleep 2 &
    locker=$!
    sleep 0.1
    sh -c "$(sy_hook 33058 UserPromptSubmit)" >/dev/null 2>&1 &
    hook=$!
    sleep 0.2
    before="$(field "claude-$SY" .status)"
    make -s -C "$ROOT" drain BIN="$SELF" >/dev/null 2>&1
    drained=$?
    check "установка ждёт хук, который уже работал" "done/0/working" \
      "$before/$drained/$(field "claude-$SY" .status)"
    wait "$locker" "$hook"
    sy 33058 Stop
  fi
  # A hook whose agent has not written the event yet does not end by itself. One that came
  # after the program was replaced runs the new version and is not waited for.
  mkfifo "$T/event"
  flock "$DISP_STATE_DIR/lock" sleep 2 &
  locker=$!
  sleep 0.1
  sy 33058 UserPromptSubmit &
  hook=$!
  sleep 0.2
  ("$DISP" drain 5 >/dev/null 2>&1; echo $? >"$T/drained") &
  drain=$!
  sleep 0.5
  "$DISP" hook somebody Stop <"$T/event" &
  late=$!
  exec 8>"$T/event"
  wait "$locker" "$hook" "$drain"
  check "установка не ждёт хук, пришедший после замены" "0/working" \
    "$(cat "$T/drained")/$(field "claude-$SY" .status)"
  sy 33058 Stop
  stays() { # stays <description> <pid of a hook that waits for its event>
    drain_out="$("$DISP" drain 1 2>&1)"
    check "установка не дождалась хука ($1) — ошибка" "1" "$?"
    # Hooks of other agents on this machine may be in the list too.
    has "и называет его процесс ($1)" " $2 " "$(printf '%s\n' "$drain_out" | grep 'процессы:') "
  }
  stays "событие в аргументе" "$late"
  exec 8>&-
  wait "$late"
  # A hook is told by its program and by the word "hook", not by the name it was started by
  # or by the agent.
  for link in disp "dispatch hooks"; do
    for agent in claude somebody; do
      "$T/Application Support/$link" hook "$agent" <"$T/event" &
      hook=$!
      exec 8>"$T/event"
      stays "$link hook $agent" "$hook"
      exec 8>&-
      wait "$hook"
    done
  done
  # Where there is no /proc, ps tells the processes. One that is missing or does not list
  # them is not "no hooks".
  PS="$T/ps"
  mkdir -p "$PS"
  for broken in "exit 1" "exit 0" "echo '1 0 init'"; do
    printf '#!/bin/sh\n%s\n' "$broken" >"$PS/ps"
    chmod +x "$PS/ps"
    drain_out="$(DISP_PROC="$T/no-proc" PATH="$PS:$PATH" "$DISP" drain 1 2>&1)"
    check "установка не может узнать о хуках (ps: $broken) — ошибка" "1" "$?"
    has "и говорит об этом (ps: $broken)" "не узнать" "$drain_out"
  done
  check "disp drain: непонятное время — код 2" "2" "$("$DISP" drain soon >/dev/null 2>&1; echo $?)"
  # A panel, a tray icon or a window is not waited for, but named with its version: by its
  # executable, since a link it was started by may have any name, also once that is replaced.
  # The old version here is this one with another number in it.
  if [ -L /proc/self/exe ] && script --version 2>/dev/null | grep -q util-linux; then
    mkdir -p "$T/old"
    version="$("$DISP" --version | cut -d' ' -f2)"
    LC_ALL=C sed "s/$version/0.8.041/g" "$SELF" >"$T/old/disp"
    chmod +x "$T/old/disp"
    check "у прежней версии свой номер" "disp 0.8.041" "$("$T/old/disp" --version)"
    ln -s "$T/old/disp" "$T/Application Support/dispatch panel"
    DISP_STATE_DIR="$T/old/state" script -qfc \
      "echo \$\$ >'$T/old/pid'; exec '$T/Application Support/dispatch panel' watch" /dev/null \
      >/dev/null 2>&1 </dev/null &
    terminal=$!
    for _ in $(seq 50); do
      panel="$(cat "$T/old/pid" 2>/dev/null)"
      [ "$(readlink "/proc/${panel:-none}/exe")" = "$T/old/disp" ] && break
      sleep 0.1
    done
    cp "$SELF" "$T/old/disp.new"
    mv -f "$T/old/disp.new" "$T/old/disp"
    drain_out="$("$DISP" drain 5 2>&1)"
    check "панель старой версии, запущенная по ссылке с другим именем, установку не держит" "0" "$?"
    has "но названа с её версией, чтобы её перезапустили" "disp 0.8.041 ($panel)" "$drain_out"
    has "и до этого не велено пользоваться disp say" "до этого не пользуйся disp say" "$drain_out"
    kill "$panel"
    wait "$terminal" 2>/dev/null
    hasnt "закрытая панель больше не названа" "($panel)" "$("$DISP" drain 5 2>&1)"
  fi
  # By ps a program goes by the path it was started by. The stand-in gives one to one of two
  # processes here.
  sleep 30 &
  window=$!
  sleep 30 &
  other=$!
  cat >"$PS/ps" <<EOF
#!/bin/sh
case "\$*" in
  *comm=*) "$(command -v ps)" "\$@" | sed -e "s|^\( *$window  *[0-9:-]* \).*|\1/Users/u/My Apps/disp-gui|" -e "s|^\( *$other  *[0-9:-]* \).*|\1display|" ;;
  *) exec "$(command -v ps)" "\$@" ;;
esac
EOF
  drain_out="$(DISP_PROC="$T/no-proc" PATH="$PS:$PATH" "$DISP" drain 5 2>&1)"
  check "окно старой версии установку не держит" "0" "$?"
  has "но названо, чтобы его перезапустили" "disp-gui ? ($window)" "$drain_out"
  hasnt "а посторонняя программа не названа" "($other)" "$drain_out"
  kill "$window" "$other"
  wait "$window" "$other" 2>/dev/null
  # A hook that can neither take the lock nor show that it writes without it writes
  # nothing: nobody would know that the record is about to change.
  flock "$DISP_STATE_DIR/lock" sleep 5 &
  locker=$!
  flock "$DISP_STATE_DIR/sessions" sleep 5 &
  looker=$!
  sleep 0.2
  sy 33059 UserPromptSubmit
  check "хук без блокировки, которого не видно, запись не меняет" "done" "$(field "claude-$SY" .status)"
  has "и говорит об этом в hook.log" "состояние заблокировано" "$(tail -n 1 "$DISP_STATE_DIR/hook.log")"
  wait "$locker" "$looker"
fi
: >"$SZ/calls"
# A conversation sent to the background goes on in another session, which the pane then
# shows. The sweep closes the old one without a new revision of its record.
SH="0c1d2e3f-0000-4000-8000-00000000d508"
HT="$T/handed.jsonl"
MOVED='{"type":"continued-in","sessionId":"old","continuedInSessionId":"new"}'
sh_hook() { # sh_hook <event>: that event of session SH, alone in pane 33
  DISP_NOW=33059 ev claude "{\"session_id\":\"$SH\",\"cwd\":\"$T/nbx-142\",\"transcript_path\":\"$HT\",\"hook_event_name\":\"$1\"}" \
    ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=33
}
handed() { # handed <description> <step> <shell command> <expected: exit code/texts/Enters/closed/revision>
  local closed rev now
  closed="$(echo "$4" | cut -d/ -f4)"
  rm -f "$DISP_STATE_DIR/sessions/claude-$SH.json" "$SZ"/on-*
  echo '{"type":"user","message":"Сделай ревью"}' >"$HT"
  sh_hook UserPromptSubmit
  sh_hook Stop
  rev="$(field "claude-$SH" .rev)"
  on "$2" "$3"
  : >"$SZ/calls"
  said "$SH" "$MSG"
  for _ in $(seq 20); do [ "$(field "claude-$SH" .ended)" = "$closed" ] && break; sleep 0.1; done
  now="$(field "claude-$SH" .rev)"
  check "$1" "$4" "$said_rc/$(typed 33)/$(entered 33)/$(field "claude-$SH" .ended)/$([ "$now" = "$rev" ] && echo same || echo new)"
}
printf '[{"id":33,"is_plugin":false,"pane_command":"claude"}]' >"$SZ/panes.json"
move="echo '$MOVED' >>'$HT'"
sweep_now="'$DISP' ls >/dev/null 2>&1"
handed "say: разговор ушёл в другую сессию до вставки, запись закрыта — код 1" sessions \
  "$move; $sweep_now" "1/0/0/true/same"
has "say: говорит, что разговор в другой сессии" "разговор продолжается в другой сессии" "$said_out"
handed "say: разговор ушёл после вставки, запись закрыта — Enter не нажат, код 5" paste \
  "( $move; $sweep_now ) >/dev/null 2>&1 &" "5/1/0/true/same"
# Nobody has looked through the transcripts yet, or nobody will: the session was accepted.
handed "say: разговор ушёл до вставки, запись ещё открыта — код 1" sessions \
  "$move" "1/0/0/false/same"
handed "say: разговор ушёл после вставки, запись ещё открыта — Enter не нажат, код 5" paste \
  "$move" "5/1/0/false/same"
# It moves while zellij is asked under the lock, which does not hold the transcript.
printf '#!/bin/sh\n%s\n' "$move" >"$SZ/move"
chmod +x "$SZ/move"
handed "say: разговор ушёл, пока читались панели, — код 1" panes "$move" "1/0/0/false/same"
handed "say: разговор ушёл, пока панели читались перед Enter, — Enter не нажат, код 5" paste \
  "cp '$SZ/move' '$SZ/on-panes'" "5/1/0/false/same"
# The record alone tells it.
record="$DISP_STATE_DIR/sessions/claude-$SH.json"
close_record="jq '.ended = true | .end_reason = \"continued\"' '$record' >'$SZ/closed.json'; mv '$SZ/closed.json' '$record'"
handed "say: сессия закрыта до вставки без новой редакции записи — код 1" sessions \
  "$close_record" "1/0/0/true/same"
handed "say: сессия закрыта после вставки без новой редакции записи — Enter не нажат, код 5" paste \
  "$close_record" "5/1/0/true/same"
# The conversation came back: what follows the mark belongs to this session.
handed "say: разговор вернулся в эту сессию — текст ушёл" sessions \
  "$move; echo '{\"type\":\"user\",\"message\":\"Дальше\"}' >>'$HT'" "0/1/1/false/same"
rm -f "$record"
panes_run "claude --resume" Done
: >"$SZ/calls"
# A failed turn is the owner's to look at.
sy 33060 UserPromptSubmit '"prompt":"Ещё"'
sy 33070 StopFailure '"error":"rate_limit"'
said "$SY" "$MSG"
check "say: ход окончился ошибкой — код 1" "error/1/0" "$(field "claude-$SY" .status)/$said_rc/$(typed 31)"
sy 33080 SessionEnd '"reason":"exit"'
said "$SY" "$MSG"
check "say: сессия закрыта — код 1" "1/0" "$said_rc/$(typed 31)"
# Outside zellij nothing can be typed.
SV="0c1d2e3f-0000-4000-8000-00000000d502"
DISP_NOW=33090 ev claude "{\"session_id\":\"$SV\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"Stop\"}" "${V[@]}"
said "$SV" "$MSG"
check "say: сессия в VS Code — код 1" "done/1" "$(field "claude-$SV" .status)/$said_rc"
has "say: говорит, что сессия не в zellij" "не в zellij" "$said_out"
# The agent left without its end: its recorded process is gone, and its pane now has a
# shell that would run the text as a command.
if [ -r /proc/uptime ]; then
  SG="0c1d2e3f-0000-4000-8000-00000000d503"
  sleep 60 &
  gone=$!
  DISP_NOW=33100 ev claude "{\"session_id\":\"$SG\",\"cwd\":\"$T/nbx-142\",\"hook_event_name\":\"Stop\"}" \
    ZELLIJ=0 ZELLIJ_SESSION_NAME=main ZELLIJ_PANE_ID=31 CLAUDE_CODE_SESSION_ID="$SG" CLAUDE_PID="$gone"
  kill "$gone"
  wait "$gone" 2>/dev/null
  panes_run "claude --resume" done
  said "$SG" "$MSG"
  check "say: процесс агента ушёл — код 1" "true/1/0" "$(field "claude-$SG" '.process.pid > 0')/$said_rc/$(typed 31)"
fi

echo
echo "итого: ok=$pass fail=$fail"
rm -rf "$T" "$VS"
[ "$fail" -eq 0 ]
```
