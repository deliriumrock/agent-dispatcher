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
