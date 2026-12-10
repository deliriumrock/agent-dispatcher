# Диспетчер сессий AI-агентов — v0

Дата: 2026-11-14. Статус: скрипт установлен в `~/.local/bin/disp` и проходит 114 проверок на симулированных событиях. На живых Claude Code 2.1.325 и Codex CLI 0.168.0 проверен короткий цикл (SessionStart → UserPromptSubmit → PostToolUse → Stop → SessionEnd).

## Что это решает

Поводом стал забытый билд под macOS: задание выдано, результат никто не забрал. Доска со статусами от этого не спасает, на неё тоже надо смотреть. Спасают две вещи, и v0 построен вокруг них:

1. **Агент сам зовёт тебя**, когда закончил длинный ход или упёрся в разрешение.
2. **Ничто не уходит из списка без твоего явного «убрать»**. Законченная сессия висит в таблице, пока ты не выполнишь `disp ok` (в панели — клавиша `x`).

Живая таблица «что сейчас работает и где» идёт третьим пунктом.

## Как устроено

```
Claude Code     ─┐
Codex CLI       ─┼─ хук ─> disp hook <агент> ─> один JSON-файл на сессию ─> disp watch (панель zellij)
Gemini CLI      ─┤                                   │                  └─> уведомление (desktop, Telegram)
Antigravity CLI ─┘                                   └─> events.jsonl (журнал смен статуса)
```

- Единица учёта — **сессия**. У одного агента их может быть сколько угодно, над одной задачей могут работать сессии разных агентов.
- **Задача** определяется автоматически: имя каталога git-репозитория (или worktree), в котором запущена сессия. Каталог запуска запоминается при первом событии сессии (поле `root`), и задача не меняется, когда агент уходит в подкаталог или во временный каталог. Claude Code передаёт каталог проекта хуку в `CLAUDE_PROJECT_DIR`; если переменной нет, он берётся из первой записи транскрипта. У остальных агентов это каталог первого события. В bash-версии 0.1.0 задача бралась из текущего каталога и плыла вслед за ним.

  Если агент запущен в общем каталоге (не внутри git-репозитория), а работает в одном из подкаталогов, задача — этот подкаталог (поле `project`). Его выдаёт файл, который агент только что записал: Claude Code и Gemini CLI передают путь в данных инструмента записи, Codex — в тексте правки `apply_patch`. Проект — каталог на пути от каталога запуска к файлу, в котором есть признак проекта: сначала ищется репозиторий (`.git`), затем манифест (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, `Makefile` и подобные); из нескольких берётся ближайший к каталогу запуска, так что вложенный пакет отдельным проектом не становится. Если признаков нет, проектом считается ближайший к файлу каталог, не считая служебных (`src`, `tests`, `docs` и подобных); такая догадка не перебивает уже известный проект, пока агент пишет внутри него. Пока агент ничего не записал, подсказкой служит его текущий каталог, если он внутри каталога запуска. Файлы вне каталога запуска (временные каталоги, настройки в домашнем каталоге) и файлы прямо в нём задачу не меняют; чтение и команды оболочки — тоже. Агент, запущенный внутри репозитория, остаётся одной задачей — этим репозиторием. Отсюда правило: одна задача — один worktree — одно имя (каталог, ветка, таб zellij, окно VSCode). Имя можно задать и вручную: `DISP_TASK=nbx-142 claude`.
- **Where** — the zellij session and pane number (`zellij:dev#3`); for an agent inside an app with a window of its own, that app: `vscode` (the editor extensions), `claude-desktop` (Claude Code in Claude Desktop), `chatgpt` (Codex in the ChatGPT desktop app), `antigravity` (an agent of the Antigravity app or its editor); otherwise the terminal name. The pane number is the one in `zellij action ... --pane-id terminal_3`.
- **Что** — краткое название, которое агент сам дал сессии. У Claude Code оно берётся из транскрипта (запись `ai-title`, после `/rename` — `custom-title`), у Codex — из его списка сессий `~/.codex/session_index.jsonl`, а если там названия нет — из заголовка панели zellij (он ставит туда «тема | проект»). Пока названия нет, показывается начало первого промпта. Название, заданное через `disp name`, агент не перетирает.
- Скрипт один, `disp`, на bash + jq. Он же принимает события от хуков и рисует таблицу.

### Статусы в таблице

| На доске | Что значит | Что делать |
|---|---|---|
| `! ЖДЁТ` | Агент остановился и ждёт разрешения или ответа | Идти в панель из колонки ГДЕ |
| `x СБОЙ` | Ход оборвался ошибкой (у Claude Code — событие StopFailure) | Смотреть `disp show <id>` |
| `x ПРЕРВАНА` | Сессию закрыли посреди работы, или процесса агента больше нет (пометка «агент закрыт») | Решить, перезапускать ли |
| `? завис` | Числится работающей, 30+ минут без событий; процесс агента жив, но команд у него нет | Идти в панель и смотреть |
| `✓ ГОТОВО` | Ход закончен, строка ещё не убрана | `disp show <id>`, потом `disp ok <id>` |
| `● работает` | Идёт ход. Если событий нет 30+ минут, но у агента идёт команда, в «ЧТО» видно её: «команда 42м: pytest -q» | Ничего |
| `◐ в фоне` | Агент закончил ответ, но ход не окончен: идёт его фоновая работа (агенты, команда, монитор, воркфлоу), и когда она кончится, он продолжит ход сам. В «ЧТО» — чего ждёт, у команды — она сама: «команда 4м: make test» | Ничего |
| `? молчит` | Числится работающей, 30+ минут без событий, а проверить процессы агента нельзя | Посмотреть самому |
| `○ простой` | Сессия открыта, заданий не было | Ничего |

Сортировка по статусу: сверху то, что требует тебя (ждёт, сбой, прервана, завис), затем работающие и молчащие, затем простаивающие, в конце готовые; внутри группы — самое давнее. В bash-версии 0.1.0 готовые шли сразу за требующими тебя. В панели `disp watch` список можно отсортировать и по другим колонкам. Колонка ПОДЗ: `1/3` — подзадачи (только Claude Code), `а2` — активные субагенты, `ф1` — фоновые задачи, оставшиеся после остановки хода.

Пример (вывод из тестового прогона):

```
ждут тебя: 1 · работают: 0 · молчат: 0 · готово: 3
ID     СТАТУС     АГЕНТ  ЗАДАЧА                 ПОДЗ    ГДЕ                ВОЗР ЧТО
0c0de1 ! ЖДЁТ     codex  nbx-142                —       vscode             5м   разрешение: Bash · Проверь подпись и нотаризацию
00a1b2 ✓ ГОТОВО   claude nbx-142                1/3 ф1  zellij:main#3      6м   Собери билд под macOS и подпиши его
0c0de2 ✓ ГОТОВО   codex  site-31                —       zellij:main#7      2м   Поправь цены на странице
siond4 ✓ ГОТОВО   gemini site-31                —       закрыта            1м   Сгенерируй варианты заголовка
```

## Установка

Нужны `bash`, `jq`. Желательны `flock`, `git`, `notify-send`, `curl` (в Ubuntu всё, кроме jq, обычно уже стоит).

### 1. Скрипт

Вытащить скрипт из этого файла (приложение A) и положить в `~/.local/bin`:

```bash
mkdir -p ~/.local/bin
awk '/^```bash title="disp"$/{f=1;next} /^```$/{f=0} f' dispatcher-v0.md > ~/.local/bin/disp
chmod +x ~/.local/bin/disp
disp doctor
```

`disp doctor` покажет, чего не хватает и от каких агентов уже приходили события.

По желанию — прогнать тесты на своей машине (приложение B):

```bash
awk '/^```bash title="test.sh"$/{f=1;next} /^```$/{f=0} f' dispatcher-v0.md > /tmp/disp-test.sh
bash /tmp/disp-test.sh ~/.local/bin/disp
```

### 2. Хуки Claude Code

Проще всего одной командой:

```bash
disp install claude
```

Она добавляет в `~/.claude/settings.json` только недостающие записи, чужие хуки и остальные ключи не трогает, а прежний файл сохраняет рядом как `settings.json.bak-disp`. Повторный запуск ничего не меняет.

After an update that moved the program — Nix and Homebrew put every version in a directory of its own — run `disp install` again. A disp hook left by the earlier install gets the new path where it stands, so its matcher, timeout and position are kept. Disp hooks that repeat one another — the same matcher and the same command apart from the program path — are reduced to one, and the one that stays is the most durable: a stable name of this program (a link kept by the package manager, `disp` from `PATH`) before its versioned path, and that before an earlier install; disp hooks that differ in anything else, such as a `NAME=value` prefix, all stay. `disp install` takes a hook for its own only when the command is a plain call, `[NAME=value …] <program> hook <agent>` with optional redirections, and the program is disp. A hook that reaches this program by a stable name — a symbolic link kept by a package manager, or the bare name `disp` found in `PATH` — is already current and is left as it is. Commands that run something else as well, wrappers and anything with substitutions are foreign and are never changed. A settings file that is a symbolic link stays a link: the new text goes to the file behind it, and when that file cannot be written — home-manager keeps it in the read-only store — nothing is changed and the message says where the link leads. Only a missing settings file is a fresh start: a file that exists but cannot be read (no permission, a directory in its place) is never taken for an empty one, nothing is changed and the message says why. The five most recent copies of the settings are kept as `settings.json.bak-disp`, `settings.json.1.bak-disp` and so on.

То же вручную, с проверкой глазами. `disp config claude` печатает готовый блок с абсолютным путём к скрипту; его надо **добавить** к существующим хукам, а не заменить ими файл:

```bash
MERGE='.[0] as $a | .[1] as $b | $a + {hooks: (reduce ($b.hooks | to_entries[]) as $e (($a.hooks // {}); .[$e.key] = ((.[$e.key] // []) + $e.value)))}'
disp config claude > /tmp/disp-claude.json
jq -s "$MERGE" ~/.claude/settings.json /tmp/disp-claude.json > /tmp/claude-settings.merged.json
diff <(jq -S . ~/.claude/settings.json) <(jq -S . /tmp/claude-settings.merged.json)
# если diff устраивает:
cp ~/.claude/settings.json ~/.claude/settings.json.bak
cp /tmp/claude-settings.merged.json ~/.claude/settings.json
```

Ручной рецепт выполнять один раз: повторный запуск добавит записи второй раз (у `disp install` этой проблемы нет).

### 3. Хуки Codex CLI

```bash
disp install codex    # создаёт ~/.codex/hooks.json или дополняет существующий
```

Потом в Codex открыть `/hooks` и **подтвердить доверие** новым хукам. Без этого Codex их молча пропускает. Любая правка определения хука (даже путь) сбрасывает доверие. Судя по описанию, доверие привязано к определению, а не к содержимому скрипта, так что сам `disp` можно обновлять без повторного подтверждения.

### 4. Хуки Gemini CLI (по желанию)

```bash
disp install gemini   # создаёт ~/.gemini/settings.json или дополняет существующий
```

### 4a. Hooks of Antigravity CLI (optional)

```bash
disp install agy      # creates ~/.gemini/config/hooks.json or adds to it; `antigravity` works too
```

agy keeps named hooks side by side; disp owns the one named `disp` and rewrites it whole, hooks under other names stay. A hook named `disp` that runs anything but disp is the user's own: install refuses to touch it and says so. The hook covers five events (`SessionStart`, `PreInvocation`, `PostInvocation`, `PostToolUse`, `Stop`) with the command `<disp> hook agy >/dev/null 2>&1 || true`. `PreToolUse` is left out: agy blocks the tool when a hook of that event fails or prints anything. agy picks up the file without a restart.

### 5. Панель и уведомления

Панель: в любой панели zellij запустить `disp watch`. Сверху сводка, ниже список сессий: в широкой панели — таблица, в узкой (до ~60 колонок) — карточки по две строки. Список обновляется сам, когда агент присылает событие.

| Клавиша | Действие |
|---|---|
| `↑` `↓`, `j` `k` | выбор строки |
| `Enter`, `d` | подробности выбранной сессии: промпт, ответ, каталог, время, подзадачи |
| `a` | принять: ответить агенту вариантом по умолчанию — нажать Enter в его панели zellij; только для строки `! ЖДЁТ` |
| `x` | убрать из списка: результат посмотрел; про работающую сессию панель сначала спросит |
| `u` | вернуть убранную сессию в список (она видна после `Tab`) |
| `g` | перейти в панель zellij, где идёт сессия |
| `n` | дать строке название |
| `l` | журнал смен статуса |
| `s` | сортировка по следующей колонке: статус, агент, задача, где, возраст |
| `S` | обратный порядок сортировки |
| `t` | лента времени вместо колонки «ЧТО»: чем сессия была занята последние часы |
| `+` `-` | масштаб ленты: 30 минут, 1, 3, 6, 12 и 24 часа |
| `Tab` | показать и убранные |
| `?` | справка по клавишам |
| `q`, `Ctrl-C` | выход |

Строки, которые требуют тебя, залиты целиком: ждущая — жёлтым, сбой и обрыв — красным; их видно при любой сортировке. Выбранную строку показывает отметка `▶` слева. У колонки, по которой отсортирован список, в заголовке стоит стрелка; сортировка не по статусу подписана ещё и в верхней строке.

Верхняя строка состояния и нижняя строка подсказок — полосы с тёмно-серым фоном, чтобы они отличались от списка. В подсказках клавиши выделены ярким. Счётчик «ждут тебя», когда он не ноль, стоит в верхней полосе жёлтой плашкой; вопрос о приёмке работающей сессии занимает всю нижнюю полосу тем же цветом. Цвета полос взяты из 256-цветной палитры (`BAR_*` в `src/tui/view.rs`) и от темы терминала не зависят.

Буквы работают и в русской раскладке. `disp watch --plain [сек]` — прежняя таблица без управления; она же включается сама, если вывод идёт не в терминал.

Уведомления на рабочий стол работают сразу, если есть `notify-send`. Для Telegram создай `~/.config/disp/env` (и `chmod 600`). Токен впиши сам, в этом документе и в скрипте его нет:

```
DISP_TG_TOKEN=<токен бота>
DISP_TG_CHAT=<chat id>
DISP_NOTIFY_MIN_SEC=120
DISP_STALE_MIN=30
DISP_AUTO_OK_ON_EXIT=0
```

Файл читается как данные, не исполняется; как у оболочки, при повторе ключа действует последняя строка, а пустое значение — то же, что ключа нет. Переменная окружения важнее файла. Работающие значок, панель и окно читают настройки при запуске: после правки файла их нужно перезапустить.

Язык интерфейса — `DISP_LANG=en`, `ru` или `uk` (в окружении или в этом же файле; окружение важнее). Без него берётся язык системы: первый из `LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`, который удалось понять (`uk_UA.UTF-8` — украинский); если он ни один из трёх — английский. На выбранном языке всё, что пишет `disp`: таблица, панель, окно, значок с меню, справка, сообщения команд и уведомления, в том числе в Telegram. То, что записано в файл сессии (название, место, деталь вроде «разрешение»), остаётся на языке, на котором его записали. Какой язык выбран, показывает `disp doctor`.

Если у тебя уже есть скрипт отправки в ops-шлюз, проще указать его: `DISP_NOTIFY_CMD=/путь/к/скрипту` — он получит текст первым аргументом.

Что и когда отправляется:

- **агент ждёт тебя** — сразу, один раз на ожидание;
- **ход закончен** — только если ход длился дольше `DISP_NOTIFY_MIN_SEC` (по умолчанию 2 минуты), чтобы не звенело на каждый короткий ответ;
- **сбой** — всегда.

В уведомлении только строка статуса: задача, агент, длительность, место. Текста промптов и кода в ней нет. Локально в файлах состояния (права 600) хранятся обрезанные первый и последний промпт и последний ответ агента, до 300 символов.

### 6. Проверка на живых агентах

Это первый запуск на реальных событиях, поэтому сначала убедиться, что поля совпадают с ожидаемыми:

1. Добавить в `~/.config/disp/env` строку `DISP_DEBUG=1`. Сырые события начнут писаться в `~/.local/state/disp/payloads.tsv`.
2. В каждом агенте: открыть сессию, дать задание с вызовом инструмента, дождаться конца хода.
3. `disp doctor` — у каждого агента должно быть «последнее событие N мин назад». `disp ls` — по строке на сессию со статусом ГОТОВО.
4. Если строки нет или статус неверный — смотреть `payloads.tsv` (какие события и поля реально пришли) и `~/.local/state/disp/hook.log`.
5. Убрать `DISP_DEBUG=1` и удалить `payloads.tsv`: в нём полные промпты и вывод инструментов.

### 7. Агенты в контейнерах

Ставить ничего не нужно. Агентов в контейнерах — dev-контейнерах VS Code, Docker, Podman — `disp` видит сам: значок, `disp watch`, `disp gui` и `disp` раз в несколько секунд заглядывают в контейнеры (`src/observe/`). Хуки в контейнере не нужны, менять настройки контейнера (`devcontainer.json`, образ) тоже: контейнер может быть общим для команды, а `disp` есть не у всех.

Что видно. Claude Code ведёт на каждый процесс файл `~/.claude/sessions/<pid>.json` с номером сессии, каталогом и `status`: `busy` — «работает», `waiting` с причиной в `waitingFor` — «ждёт тебя» (так и при запросе разрешения в расширении VS Code, проверено), `idle` — ход закончен. Codex пишет журнал сессии `~/.codex/sessions/ГГГГ/ММ/ДД/rollout-*.jsonl`: `task_started` — «работает», `task_complete` — «готово». Запросы разрешения Codex в журнал не пишет, поэтому ждущий разрешения Codex выглядит работающим. Служебные потоки Codex (проверка Guardian, субагенты) пропускаются. Промпт, ответ и название берутся из транскрипта Claude (`last-prompt`, `assistant`, `ai-title`) и из журнала Codex и его `session_index.jsonl`; задача и ветка — по git внутри контейнера.

Как. На Linux у контейнера общее с хостом ядро: процессы агентов видны в `/proc`, а файлы — через `/proc/<pid>/root`, если агент запущен от того же пользователя (dev-контейнеры так и делают: пользователь контейнера получает uid хоста). Контейнер узнаётся по своему пространству имён файловой системы и cgroup движка (`docker-<id>.scope`, `libpod-…`, `cri-containerd-…`, `crio-…`), поэтому агенты в песочницах snap и flatpak, у которых свои хуки, не попадают сюда дважды. Где так не видно — контейнер под другим пользователем или macOS, где Docker Desktop держит контейнеры в виртуальной машине, — `disp` спрашивает движок: `docker exec -u 0 <контейнер> sh -c …` (или `podman`). В контейнер ничего не ставится: короткий сценарий `sh` читает `/proc` контейнера и файлы агентов; нужны только `sh` и обычные утилиты, есть и в busybox. Через `/proc` смотрится раз в 2 секунды (весь `disp ls` — около 35 мс), командой движка — раз в 5 секунд (`docker ps` и один `exec` на контейнер, не дольше 5 секунд на ответ). Значок, панель и окно смотрят в отдельном фоновом потоке и не ждут движок: зависший контейнер не задерживает ни клавиши, ни меню. `disp ls` смотрит сам перед тем, как вывести таблицу. Агент другого пользователя узнаётся по cgroup, которая читается всегда, а прочитать его файлы с хоста не даёт ядро: тогда в его контейнер смотрим командой движка, а пока не посмотрели, его сессии не трогаем.

Перемены становятся теми же событиями, что от хуков (`hook::step`): «начал ход», «ждёт», «закончил», «закрыт». Поэтому уведомления, журнал смен статуса, приёмка и лента работают как обычно; уведомление шлёт тот процесс, который заметил перемену первым (обычно значок), остальные видят её уже записанной. В колонке ГДЕ — `контейнер <8 знаков id>`. Сессия, которой в контейнере больше нет (агент вышел, контейнер остановлен), закрывается; если в контейнер заглянуть не удалось, его сессии не трогаются. Пока ход идёт, время сессии обновляется раз в минуту, и она не становится «молчащей». У Claude Code за этим стоит процесс, сверенный по времени запуска. Журнал Codex с процессом не связан, поэтому сессия Codex живёт, пока пишется её журнал: если агент пропал посреди хода, а другой Codex в том же контейнере работает, время не продлевается, и через `DISP_STALE_MIN` строка становится «молчит», а не работает вечно. Журналы Codex отбираются по времени изменения, а не по каталогу дня: каталог назван по дню создания сессии, а продолжить можно и давнюю. Проверка процессов молчащих сессий (раздел о 0.8.004) такие сессии не смотрит: номера процессов контейнера на хосте ничего не значат.

`DISP_CONTAINERS=0` выключает наблюдение, `DISP_CONTAINERS=exec` смотрит только командой движка (для проверки).

## Работа каждый день

```
disp                 таблица незакрытых сессий
disp watch           живая панель: выбор строки, приёмка, подробности, переход к агенту
disp show <id>       подробности: промпты, последний ответ агента, подзадачи, каталог
disp ok <id>         убрать из списка: результат посмотрел; можно по имени задачи: disp ok nbx-142
disp ok --ended      убрать все закрытые сессии разом
disp ok -f <id>      убрать активную сессию, если она на самом деле мертва
disp yes <id>        ответить ждущему агенту «да»: Enter в его панели zellij (то же, что `a` в панели)
disp name <id> ...   дать строке понятное название
disp log [N]         журнал: что меняло статус, пока тебя не было
disp ls -a           показать и убранные; disp ls --json — данные для своих инструментов
disp gui             графическая оболочка: в панели — через term-everything
disp gc              удалить убранные записи старше 7 дней
disp label           подписать панели zellij открытых сессий: «#номер название»
disp unlabel         снять эти подписи со всех панелей
```

Правило, ради которого всё затевалось: **`disp ok` — только когда результат у тебя в руках.** Агент запустил сборку в CI и закончил ход — строку не убирать, а переименовать: `disp name <id> "жду macOS-билд из CI"`. Она останется наверху списка.

Защита от самообмана встроена:

- `disp ok` отказывается убирать сессию, которая ещё работает или ждёт тебя;
- если убранная сессия снова закончила ход, упала или запросила разрешение, она возвращается в список;
- закрытие сессии само по себе ничего не убирает (переключатель `DISP_AUTO_OK_ON_EXIT=1` убирает строку при явном выходе, когда список начнёт раздражать).

## Что проверено и что нет

Проверено тестами (приложение B, 114 проверок, все проходят):

- полный цикл Claude Code, Codex и Gemini CLI на событиях, собранных по документации;
- несколько одновременных сессий одного агента и двух агентов над одной задачей;
- хук не мешает агенту: всегда код 0, ничего не пишет в stdout для Claude, Codex и Antigravity CLI, отдаёт `{}` для Gemini. Проверено на пустом вводе, битом JSON, событии на 400 КБ, отсутствии jq, недоступном каталоге, испорченном файле состояния;
- 30 одновременных событий одной сессии ничего не теряют;
- файл настроек не исполняется как shell; файлы состояния не создаются вне своего каталога;
- `disp install` keeps foreign hooks and all other keys, duplicates nothing on a second run, repairs the path in a hook of an earlier install where it stands, leaves foreign commands that merely look like a disp hook alone, writes through a symbolic link, keeps earlier copies of the settings and does not touch a broken settings file.

Задержка одного вызова хука в тестовой среде — около 40 мс.

Не проверено:

- **Claude Code: события вне короткого цикла.** Живой прогон (2.1.325, режим `-p`) подтвердил SessionStart, UserPromptSubmit, PostToolUse, Stop и SessionEnd с ожидаемыми полями (`last_assistant_message`, `background_tasks`, `reason`). PermissionRequest, Notification, TaskCreated, TaskCompleted, SubagentStart, SubagentStop и StopFailure есть в схеме настроек этой версии, но вживую ещё не приходили.
- **Codex: события вне короткого цикла.** Имена событий сверены с бинарником codex-cli 0.168.0 и со страницей документации (официальный адрес перенаправляет на learn.chatgpt.com/docs/hooks); отсюда появились Interrupt и SessionEnd с таймаутом 3 с. Живой прогон (`codex exec`, после подтверждения доверия в `/hooks`) подтвердил SessionStart, UserPromptSubmit, PostToolUse, Stop и SessionEnd с ожидаемыми полями. PermissionRequest, SubagentStart, SubagentStop и Interrupt вживую ещё не приходили.
- **Расширения VSCode.** Расширения Claude Code и Codex должны читать те же настройки и вызывать те же хуки, но я этого не проверял.
- **Antigravity CLI.** The events and their fields were seen live with agy 1.5.24, in print mode and interactively, through a project hooks file (`.agents/hooks.json`). The global file `~/.gemini/config/hooks.json` that `disp install agy` writes has not been seen firing yet, nor has a subagent (`rootConversationId` different from `conversationId`), nor `Stop` with `fullyIdle` false or `USER_CANCELED`. A subagent's transcript is taken from its own events; when they name none, it is looked for next to the root one (`brain/<conversation>/…`). That layout, and what a subagent's `lastUserInput` holds, are inferred, not seen. That the Antigravity app and its editor keep transcripts under `antigravity/` and `antigravity-ide/` comes from the documentation bundled with agy.
- **Desktop apps.** That Codex in the ChatGPT desktop app runs the hooks of `~/.codex` follows from its server's environment (no `CODEX_HOME`, so the default home) and from the Codex source; no live session of the app has been seen by the dispatcher yet. Whether the Code tab of Claude Desktop runs the hooks of `~/.claude/settings.json` has not been checked.
- Уведомления через `notify-send` и Telegram: в тестах проверен только общий механизм (через `DISP_NOTIFY_CMD`).

## Ограничения v0

- **Roo Code не охвачен**: готового механизма хуков у него я не нашёл.
- **Подзадачи есть только у Claude Code** (события TaskCreated и TaskCompleted). У Codex и Gemini колонка будет пустой.
- **«Где» — это сессия zellij и номер панели, не имя таба.** Имя таба хуку недоступно, поэтому и нужно правило «таб называется как задача».
- **Конец сессии Codex** приходит событием SessionEnd только при штатном закрытии (или через 30 минут простоя без клиента). Убитую сессию Codex в zellij проверка процессов через 30 минут покажет как ПРЕРВАНА: окна Codex в её каталоге больше нет. В VS Code окна нет и у живой сессии, там строка останется «молчит», её снимает `disp ok -f`.
- **Прерывание по Esc.** В Codex приходит событие Interrupt: строка становится ГОТОВО с пометкой «ход прерван» и ждёт приёмки. В Claude Code события остановки нет: строка останется «работает»; обычно её чинит уведомление о простое, а если его не было, через 30 минут проверка процессов покажет «завис».
- **Проверка процессов молчащей сессии** (с 0.8.004) отличает долгую команду от зависшего или закрытого агента, но видит только Claude Code и Codex. Процесс Claude Code запоминает хук; у записей, сделанных до 0.8.004, его нет, и они «молчат», пока не придёт следующее событие. Gemini всегда «молчит». Порог молчания меняется через `DISP_STALE_MIN`.
- **A Codex turn that ends with an error** (since 0.8.037). Codex 0.175 runs no hook when a turn ends with an error, such as a spent usage limit: no Stop, and it has no hook for errors. It only writes `task_complete` with `error` to the rollout of the session. The hooks of the session's own thread name their turn (`turn_id`, kept in `Session::turn_id`; a prompt without one clears it) and its rollout; a hook of a child agent names the child's turn and rollout, so only the session's own hooks change `Session::transcript`. Once a working or waiting session has said nothing for 5 seconds, the sweep reads the last MiB of its rollout (`Session::transcript`, `observe::codex_turn_end`) and ends that turn as the hook would have. An error makes it "failed" with the ⛔ notification: for a spent usage limit (`usage_limit_exceeded`) the detail says until when. The time is the one the message of the failure gives ("… try again at Dec 10th, 2026 9:49 AM.", or only "9:49 AM" on the day of the failure), and the detail keeps those words ("usage limit spent until Dec 10th, 2026 9:49 AM"). Codex takes that time from the answer that refused the turn and writes it as a time of the clock in its own local time, without the offset (`format_retry_timestamp` in `codex-rs/protocol/src/error.rs`). So the words name no moment here: the same words mean another moment in another time zone, and two moments in one time zone when the clocks go back. They are neither converted nor matched against the counts of tokens (`observe::failure_reset`). The counts before the failure may show another reset for the same limit. Only when the message gives no time ("try again later") does the latest count of the limit behind the failure that shows its windows give it, in local time ("usage limit spent until 10.12 11:49"). That limit is the one the message names ("usage limit for <name>"), or, when it names none, the only one still spent when the failure was written (by the `timestamp` of the record). Several limits may be spent at once, each until its own time. A later count that shows the limit restored gives no time, and a time of the counts that has passed by the sweep is left out. The words of the message stay as they are, since the moment they mean is not known. For other errors the detail is the message of Codex. A turn that completed is "done", an aborted one "turn interrupted". A session that waits for a child agent after its own turn ended with the hook (`Session::turn_over`) is not read: that end is already applied. As for other changes the sweep makes, the record must be untouched since the sweep read it and still in that turn, under the lock. The answer is kept while the rollout keeps its size; an end further back than the last MiB is not seen.
- **Antigravity CLI** (since 0.8.034) reports neither a question it asks nor an Esc in the middle of a turn nor the end of the session. Since 0.8.035 the sweep reads the zellij pane of a working or waiting agy session instead (`zellij action dump-screen`, `antigravity::choice`). A question is two or more answers numbered from 1, exactly one of them marked as selected (`>`, `❯`, `›` and the like), at the bottom of the pane. An answer may wrap onto lines indented past its number; below the last one at most four lines of hints may follow, and no part of the prompt box (a horizontal rule, a bare prompt mark). Words are not read, so any language works, and the session shows the question line, or the answers when there is none. The question is told apart by a digest of its whole block (`Choice::key`, kept in `Session::question_key`): from the heading above the nearest horizontal rule down to the last answer and the lines it wraps onto, so the file it asks about and its preview too. Lines are taken as drawn, spaces inside them included, since they can matter (the indent of a line in a diff, two spaces in a file name); only blank lines, rules and the mark of the selected answer are left out. A moved cursor leaves the key as it is; the same words about another file, or a pane drawn anew at another width, give another key, and the question is taken anew. Every question the session starts to wait on also gets the next number (`Session::question_no`), the same question asked again included, and keeps it while it stays open. A record removed with `disp gc` and made anew counts from the start again, so a question is told by the start of its record too (`Session::started`): `disp gc` removes a record only a second or more after its last change, and the new one starts later. A numbered list in a reply has no selected item, and a request of the user echoed as `> 1. …` stands above the prompt box, which agy hides while it asks, so neither is taken for a question. A question makes the session "waiting" with the notification of a permission request (`Action::Asked`); another question in its place, even in the same words, replaces it with a notification of its own. Background work the turn waits for is kept. The session works again on the next hook event of its own, or when two looks in different seconds, by any process, find no question (`Action::Answered`, `Session::unseen`); one look could catch a redraw. An event of a child agent between the two looks leaves the question open and the first look counted. Only the session the pane shows is looked at: one whose recorded process is neither gone, nor stopped with Ctrl+Z, nor in the background of its terminal, and the only such open session in that pane. A process in the foreground of its own terminal is not enough, since a terminal multiplexer inside the pane gives each window a terminal of its own; two such sessions in one pane are ambiguous, and neither is looked at. Idle and finished sessions are not looked at, since a menu then is one the user opened. A look changes the record only under the lock, waiting for it at most 200 ms, and only if the record is still open, not accepted and at the same revision (`Session::rev`, raised by every step); a hook that came in meanwhile wins. By the records as they are under the lock, the session must also still be the only one the pane may show: another conversation may have come to the pane while it was read. A sweep reads the panes before anything else, all at once and by one deadline two seconds away: a zellij that hangs costs it that time once, and the panes of another zellij are read all the same. A pane not read in time does not count as silence, so a held turn is not ended for it; a pane zellij cannot show at all does not keep the turn. The end of a held turn for silence also checks, under the lock, that the record is open, not accepted and at the same revision, so a session removed with `disp ok` meanwhile stays removed; without the lock nothing is written, and the next sweep tries again. `disp yes` and the "yes" buttons read the pane themselves. Enter goes only to a working or waiting session the pane shows, only while a question is there, only if it is the question the row showed when you chose it, by the start of the record, the number and the key (`Session::shown_question`: the panel and the window pass the one their row showed, and an item of the tray menu carries the one it was built with; `disp yes` takes the one of the record as it read it), so a "yes" chosen for one request never answers a later one in the same words, and only with the first answer selected. All of it is decided by `panes::approve` under the lock of the state, and without the lock (busy for three seconds) no Enter goes; after the pane is read the record is read once more and must still show that question in the same place, and by the records as they are then the pane must still show this session alone, since a hook that waited too long for the lock writes without it, and another conversation may have come to the pane. So it never reaches a draft in the prompt, a menu you opened, or a question that replaced the one you read. Outside zellij a question still looks like work, and an interrupted turn stays "working" until the next prompt. The hook records the `agy` process; the sweep, and `disp ok`, `disp name` and `disp label` before they select, mark the session closed once that process is gone, an accepted one too (Linux only: on macOS such a session stays open until `disp ok`). The label of its pane stays until another session labels the pane or `disp unlabel` removes it: the exit is noticed late, when the pane may belong to another session or carry a title set by hand. A turn held for background work ends after `DISP_STALE_MIN` without events and without changes of its transcript or of the transcripts of its working subagents, as a Claude Code turn held for a server does.
- **Агенты в контейнерах** (с 0.8.013) видны без хуков, но грубее: у Codex нет «ждёт разрешения», подзадач и субагентов не видно ни у кого. Контейнеры на другой машине (Codespaces, удалённый Docker) не видны. Агента под другим пользователем без доступа к `docker`/`podman` не видно.
- **Работа вне агентов не видна**: ручные задачи, CI, рендеры. Для них нужен реестр задач (Backlog.md), это отдельный слой.

## Дальше

### Панель на Rust с графикой

**Состояние на 2026-11-14: этап 1 (ядро) готов.** В этом каталоге лежит Rust-версия (`Cargo.toml`, `src/`): тот же хук и те же команды, тот же формат файлов. Она проходит тот же набор проверок (`bash test.sh target/release/disp`), на живом состоянии печатает то же, что bash-версия, и установлена как `~/.local/bin/disp`. Вызов хука занимает около 2 мс вместо 48. Bash-версия сохранена как `~/.local/bin/disp.sh`; вернуть её: `cp ~/.local/bin/disp.sh ~/.local/bin/disp`. Сборка: `cargo build --release`.

**Номер сборки, оболочка в основной ветке, сборка 0.8.003.** Третья цифра версии теперь номер сборки и показывается тремя знаками: `disp 0.8.003` в `disp --version`, в шапке `disp watch` и в шапке окна оболочки. В `Cargo.toml` номер записан без нулей (`0.8.3`, раздел `[workspace.package]`, общий для `disp` и `disp-gui`): semver не допускает ведущих нулей, строку для показа собирает `build.rs`. `make bump` повышает номер; его повышают перед каждой сборкой, которая уходит в работу, чтобы по шапке было видно, что запущена новая. Ветка `gui` влита в основную: `make install-gui` ставит `disp-gui` в `~/.local/bin`, и `disp gui` запускается без пути к каталогу сборки.

Нижняя строка `disp watch`: с 0.8.0 подсказка стала длиннее, и в панели шириной 79 колонок первой пропадала «Enter подробности». Теперь подсказки разделены одним пробелом, а не двумя, и по мере сужения панели первыми уходят выход, сортировка, лента и справка; Enter держится дольше всех. В 79 колонках: `Enter подробности a принять x убрать g перейти s сорт. t лента ? справка`.

**Панель выходит, когда пропал терминал, сборка 0.8.005.** Найдено по нагрузке на процессор: `disp watch`, оставшаяся после закрытой сессии zellij, 2,8 часа занимала 94% ядра. Когда терминал пропадает, crossterm при чтении клавиш получает конец потока или EIO и читает по кругу, не возвращаясь в цикл панели. Поэтому флаг остановки, который ставят SIGHUP и SIGTERM, панель не проверяла, и даже SIGTERM её не останавливал. Теперь обработчик сигналов даёт панели секунду выйти самой, а потом завершает процесс. Сторожевой поток раз в 2 секунды проверяет терминал (`isatty`: на запросы к пропавшему терминалу ядро отвечает EIO) — на случай, когда сигнал до панели не дошёл. `disp watch --plain` выходит, когда закрыт её вывод. Проверка — `dev/hangup.py`: сборка 0.8.004 в обоих случаях не вышла за 6 секунд и занимала ядро целиком; 0.8.005 выходит через 1 с по SIGHUP и через 3 с без него. В обычной работе панель занимает около 0,1% ядра (10 мс процессора за 10 секунд), вызов хука — около 2 мс, у Codex на промпт — около 20 мс: он спрашивает у zellij заголовок панели.

**Значок в трее на Linux и macOS, сборка 0.8.006.** Отдельный пакет `tray/`, программа `disp-tray`; `disp tray` запускает её в фоне, в своей группе процессов, и второй значок не появится: запущенный держит замок `tray.lock` в каталоге состояния. Значок — кружок, нарисованный в памяти, с числом точечным шрифтом: жёлтый — столько сессий ждут человека (ждёт, сбой, прервана, завис), зелёный — столько готовых, голубое кольцо — сессии работают, серое — открытых нет. Меню: сводка, группы «Ждут тебя», «Готово», «Работают» (до 10 сессий в каждой), у сессии подменю со статусом, местом и кнопками «Ответить «да»» (только ждущей), «Перейти к панели» (только в zellij), «Убрать из списка» (только неработающей); внизу «Открыть панель» (`disp-gui` окном) и «Убрать значок». Кнопки перечитывают файл сессии под блокировкой, как `disp yes` и `disp ok`; неудача показывается уведомлением. Значок раз в секунду смотрит на каталог сессий и раз в 30 секунд пересчитывается сам; меню перестраивается, только когда изменилось то, что в нём написано. Крейт `tray-icon`: на Linux с бэкендом `ksni` — StatusNotifierItem по D-Bus, без GTK и libappindicator, главный поток только ждёт нажатий; на macOS — строка меню AppKit, цикл событий ведёт `tao`, без значка в Dock. `disp tray --autostart` пишет `~/.config/autostart/disp-tray.desktop` или агента launchd `~/Library/LaunchAgents/local.disp-tray.plist` (с нынешним `PATH`, иначе launchd не найдёт zellij из Homebrew). Проверено на Ubuntu 26.04 с GNOME 50: меню прочитано и нажато через D-Bus (`com.canonical.dbusmenu`), «да» дошло Enter-ом до панели zellij, цвет менялся вслед за файлами; без событий значок не тратит процессор (0 мс за 10 секунд), памяти — 5 МБ. На macOS код проверен только сборкой (`cargo check`/`clippy` для `aarch64-apple-darwin` и `x86_64-apple-darwin`). Заодно для macOS: уведомления рабочего стола идут через `osascript`, а проверка процессов, не найдя `/proc`, отвечает «неизвестно» — раньше молчащий Codex в zellij там считался бы закрытым.

**Панель и значок одной командой, порядок как в таблице, сборка 0.8.007.** `disp watch` (кроме `--plain`) и `disp gui` сами показывают значок в трее, если его ещё нет; значок один на каталог состояния и остаётся, когда панель закрыта. Не показывают при `DISP_TRAY=0`, в сеансе SSH (`SSH_CONNECTION`: значок появился бы на рабочем столе, которого не видно) и без рабочего стола (нет `WAYLAND_DISPLAY` и `DISPLAY`; на macOS рабочий стол есть всегда). Значок запускается через промежуточную `sh`, которая сразу выходит: он не становится дочерним процессом панели и не остаётся зомби, когда его убирают. Переменные zellij ему не передаются: он ведёт себя одинаково, откуда бы его ни запустили. Путь к программе можно задать `DISP_TRAY_BIN`. Меню значка идёт в порядке таблицы: «Ждут тебя», «Работают», «Простой» (раньше простаивающих в меню не было), «Готово»; по тому же старшинству выбирается вид значка — зелёный с числом готовых, только когда ничего не работает. Проверено: `disp watch` в фоновой сессии zellij поднял значок с тестовым состоянием, меню шло в новом порядке; после закрытия сессии панель вышла, значок остался.

**Число на каждом виде значка, сборка 0.8.008.** Значок — всегда кружок с числом сессий той группы, которая задала его цвет: жёлтый — сколько ждут человека, синий — сколько работают (молчащие считаются с работающими, как в меню), зелёный — сколько готово, когда ничего не работает, серый — сколько простаивают. Пустое серое кольцо осталось только для случая, когда открытых сессий нет. Синий и серый стали заливкой, а цвета чуть темнее: белые цифры на прежнем голубом и светло-сером в 16 пикселях не читались.

**Исправления по ревью и значок крупнее, сборка 0.8.009.** Ревью PR #2 нашло три ошибки, все подтвердились. Первая: `disp tray` запускал значок через `sh -c '"$0" &'` и считал успехом выход оболочки, поэтому при неверном `DISP_TRAY_BIN` или файле без права исполнения писал «значок в трее запущен» с кодом 0. Теперь `disp` запускает `disp-tray --detach` и ждёт его: ошибку запуска самой программы возвращает `spawn`, а `--detach` запускает значок отдельным процессом, сразу выходит и сообщает результат кодом (0 — запущен, 3 — уже в трее) и текстом. Значок по-прежнему не становится дочерним процессом панели. Что запущенный так значок пишет о своих ошибках, попадает в `tray.log` в каталоге состояния. Вторая: `notify::spawn` бросал запущенный процесс, не дожидаясь его. Хуку это не вредит, а значок и панель живут часами, и у них копились зомби: каждое уведомление об ошибке нажатия, каждая подпись панели zellij. Теперь завершившийся процесс забирает фоновый поток; тест запускает несколько процессов и проверяет, что у теста не осталось детей. Третья: путь с `%` в строке `Exec=` файла автозапуска. По спецификации знак пишется `%%`, и так он теперь и пишется, но проверка через Gio показала, что GNOME такой файл не загружает вовсе: Gio сверяет программу из `Exec=` с диском, не раскрывая `%%`. Без экранирования он вырезает `%f` из пути. Надёжного способа нет, поэтому `--autostart` отказывается от такого пути и объясняет почему. Значок: кружок теперь во весь квадрат (было 42 пикселя из 44), цифры крупнее (точка шрифта 4,6 пикселя вместо 4, у «9+» — 3,3 вместо 3) и сглажены. Больше сделать нельзя: расширение AppIndicator рисует любой значок в квадрате 16×16 точек (`PANEL_ICON_SIZE`). Крупнее — только настройкой самого расширения `icon-size`, и она меняет все его значки.

**Честный ответ о запуске значка, сборка 0.8.010.** Повторное ревью нашло последнюю форму ложного успеха: `--detach` выходил с кодом 0, как только значок запустился процессом, ещё до того, как тот подключился к D-Bus. Без шины значок тут же падал, ошибка попадала только в `tray.log`, а `disp tray` писал «запущен». Теперь `--detach` запускает значок со скрытым ключом `--detached-child` и каналом вместо stdout. Значок, показавшись или не сумев, пишет в канал одну строку — `ready`, `running` (замок уже занят) или текст ошибки — и отпускает канал: `dup2` ставит на место stdout `/dev/null`, так что `--detach` видит конец канала и выходит, а поздняя запись в stdout не обрывает работающий значок. `--detach` ждёт ответа не дольше 10 секунд; значок, который молчит дольше, останавливается, чтобы не появиться после сообщения о неудаче. Без шины `disp tray` теперь пишет «не удалось запустить: … значок не создан: D-Bus connection error: …» с кодом 1; ответ при удаче приходит за ~10 мс. На macOS значок отвечает из первого события цикла AppKit, где он и создаётся. Тесты: протокол на подставных процессах (ответ, «уже в трее», ошибка, молчаливый выход, таймаут) и настоящий `disp-tray --detach` без шины и на своей шине `dbus-daemon` (код 0, значок работает после выхода `--detach`, повторный запуск — код 3).

**Значок — плашка вместо круга, сборка 0.8.011.** Круг уже занимал весь квадрат 16×16 точек, который расширение AppIndicator отводит значку (`_setImageContent(…, scaledSize, scaledSize)`, `icon-size` 0 — это `PANEL_ICON_SIZE`), и вырасти мог только вместе со всеми значками панели. Теперь значок — квадрат во весь значок со скруглёнными углами радиусом в четверть стороны (в панели — 4 точки из 16): цветного места примерно на 20% больше, чем у круга. Пустой значок — рамка той же формы. Цифры прежние. Тест проверяет, что стороны закрашены целиком, кроме скруглений, что угол закрашен там, куда круг не доходил, и что закрашенная площадь больше круга во весь значок не меньше чем на 15%. Картинки сравнены глазами в 16×16 на тёмной и светлой панели.

**Сводка в порядке таблицы, сборка 0.8.012.** Счётчики шли «ждут тебя · готово · работают · молчат», а таблица и меню значка — «ждут тебя, работают, простой, готово». Теперь везде порядок таблицы: «ждут тебя · работают · молчат · готово» — в строке над таблицей `disp`, в верхней полосе `disp watch` (и в узкой: `! 1  ● 1  ? 0  ✓ 1`), в шапке `disp-gui` и в первой строке меню значка. В меню значка «простой» стоит между молчащими и готовыми, где простаивающие и в таблице (`Counts::line_with_idle`), и, как прежде, только когда они есть. Нулевые счётчики, как и прежде, видны.

**Агенты в контейнерах, сборка 0.8.013.** Агент, работавший в dev-контейнере VS Code, в списке не появлялся: в контейнере нет ни `disp`, ни хуков, а события легли бы в каталог состояния контейнера. Менять настройки контейнера ради `disp` не стоит — контейнер бывает общим для команды. Теперь `disp` смотрит в контейнеры сам, снаружи (раздел «7. Агенты в контейнерах»): через `/proc` хоста на Linux и командой `docker exec`/`podman exec` там, где так не видно, в том числе на macOS. Перед этим проверено, на что можно опереться: у Claude Code файл `sessions/<pid>.json` с `status` есть и в режиме расширения VS Code, и запрос разрешения там ставит `waiting` с `waitingFor: "permission prompt"` (запуск с теми же ключами, что у расширения, и командой, требующей разрешения); у Codex в журнале есть начало и конец хода, а запросов разрешения нет. Новое поле сессии `container` отличает такие записи: их не трогает проверка процессов, а запись, которую ведут хуки, наблюдатель не перебивает. На живом контейнере nebularix оба пути дали одно и то же: две сессии Claude Code и одну Codex с их названиями; через `/proc` — 35 мс на весь `disp ls`, через `docker exec` — 565 мс вместе с первым чтением подробностей. Заодно: пустой каталог `.git` (такой нашёлся в `app-desktop`) больше не считается репозиторием — git его тоже пропускает, — и задача там теперь `nebularix@ветка`, как и у хуков. Приёмочный набор ставит `DISP_CONTAINERS=0`: агенты машины, где он идёт, в тестовый список не попадают.

**Исправления по ревью наблюдателя, сборка 0.8.014.** Ревью PR #8 нашло шесть ошибок, все подтвердились. Первая: состояние Codex искалось по словам `task_started`, `task_complete` в любом месте строки журнала, и сообщение агента «Checking task_complete handling» посреди хода делало сессию «готовой» с ложным уведомлением; теперь событием считается только точный `payload.type` после разбора JSON. Вторая: у агента другого пользователя `ns/mnt` не читается так же, как `environ`, а это чтение стояло раньше определения контейнера — контейнер не попадал в «невидимые», запасной путь через движок не включался, а его сессии могли закрыться; теперь контейнер узнаётся сначала по cgroup, а отказ в доступе значит «не вижу», а не «нет». Третья: журналы Codex отбирались по каталогу дня, и продолженная давняя сессия (журнал в каталоге её создания) не находилась; теперь — по времени изменения во всех днях, как и в сценарии для движка. Четвёртая: все процессы Codex с общим каталогом подтверждали жизнь всех свежих журналов, и сессия убитого посреди хода Codex, пока в контейнере работал другой, вечно «работала»; теперь время сессии Codex продлевается только по записи в её журнал, и такая сессия через `DISP_STALE_MIN` становится «молчит». Пятая: неудачное чтение первой строки журнала (её ещё не дописали) запоминалось навсегда, и значок больше не видел сессию; теперь запоминается только разобранная строка. Шестая: значок, панель и окно смотрели в контейнеры в своём потоке, и неотвечающий `docker exec` задерживал клавиши и меню — ревью намерило 9,5 секунды на `q`; теперь смотрит один фоновый поток на процесс, а интерфейс видит перемены по файлам сессий. Та же проба (настоящий `disp watch` в PTY, подставной `docker`, который не отвечает на `exec`): `q` обработана сразу, при висящем `docker exec`. На каждую из пяти ошибок разбора добавлен тест.

**Три языка интерфейса, сборка 0.8.015.** Интерфейс был только русским, а репозиторий станет открытым. Теперь `disp`, панель, окно, значок, справка и уведомления говорят по-английски, по-русски или по-украински: `DISP_LANG`, иначе язык системы, иначе английский (`src/i18n.rs`). Строки переводятся на месте макросами `tr!("English", "Русский", "Українська")` (с аргументами, как у `format!`) и `t!` (неизменная строка): все три языка стоят рядом, пропустить один не даст компилятор, новых зависимостей нет. Надписи окна (Slint) ставит программа через глобальный объект `Texts`. Одна логика зависела от текста — `disp install` решал, печатать ли подсказку, по словам «изменений нет»; теперь по признаку «файл изменён». Ширины выдержаны на всех языках: подписи статусов не шире колонки (10 знаков; «x ОБІРВАНА»), возраст — не шире четырёх (`59с`, `12хв`, `23г`, `9д`), это проверяют тесты. Украинская раскладка: клавиша `s` там — `і`, панель понимает и её. Файл автозапуска получил описание на трёх языках (`Comment`, `Comment[ru]`, `Comment[uk]`). Модульные тесты ядра идут по-русски, остальные тесты и приёмочный набор ставят `DISP_LANG=ru`; английский и украинский проверяют отдельные тесты: таблица, полоса и заголовки панели, язык из файла настроек и из системы, откат на английский для чужой локали.

**Узкое окно и английский README, сборка 0.8.016.** Ревью PR #10 нашло: украинская подпись «чекають на тебе» длиннее русской, и в окне шириной 420 px (наименьшая — 360) счётчик «готово» уходил за край. Теперь программа решает по ширине окна, что поместится в верхнюю полосу (`header_fit` в `gui/src/main.rs`), как она уже решает про ленты времени: привязка к ширине прямо в разметке зациклила бы расчёт раскладки. Нужную ширину она не угадывает, а берёт из разметки: невидимые копии надписей отдают свою предпочтительную ширину (`title-width`, `badges-width`, `compact-width` и другие). Счётчики важнее всего: сначала справа налево уходят версия, время и сортировка, а если тесно и без них, подписи счётчиков сжимаются до значков `! ● ? ✓`, как в узкой панели `disp watch`. Проверено отрисовкой настоящего окна на трёх языках при 360, 420, 640 и 960 px: все четыре числа видны всегда; русский при 420 px показывает полные подписи без надписей справа, украинский — значки с сортировкой и временем. README переведён на английский (репозиторий станет открытым); русский текст — в `README.ru.md`, ссылки друг на друга вверху.

**Повтор ключа в файле настроек, сборка 0.8.017.** После `echo 'DISP_LANG=uk' >> env` и затем `echo 'DISP_LANG=en' >> env` язык оставался украинским: при повторе ключа `disp` брал первую строку файла, а для файла в стиле оболочки естественно последнее присваивание. Ошибка касалась любой настройки. Теперь, как у оболочки, действует последняя строка, а пустое значение (`DISP_LANG=`) — то же, что ключа нет; окружение по-прежнему важнее файла. Тест на разбор файла и проверка в приёмочном наборе: `uk`, пустое, `en` дают `en`.

**Codex из VS Code — «?» в колонке ГДЕ, сборка 0.8.018.** Сессия Codex из расширения VS Code показывала место «?». Хуки такой сессии исполняет сервер расширения (`~/.vscode/extensions/openai.chatgpt-…/codex app-server`), а `disp` принимал его за общий фоновый процесс Codex и искал окно терминала с тем же каталогом, которого у сессии из редактора нет. Теперь хук различает, кто его запустил (`codex_host` в `src/detect.rs`): сервер из каталога расширения редактора — место `vscode`, как у Claude Code в VS Code; общий фоновый процесс — по-прежнему поиск окна; сам агент — окружение хука. Каталог расширения узнаётся и у `~/.vscode-server` (удалённые и контейнерные окна), и у ветвей VS Code вроде Cursor. Проверка в приёмочном наборе запускает хук под поддельным сервером расширения; на сборке 0.8.017 она падает.

**Claude в фоне — «завис» и пустая сессия, сборки 0.8.019, 0.8.020 и 0.8.022.** Сессию Claude Code отправили в фон, и в списке остались две лишние строки. Прежняя сессия висела «? завис»: Claude Code продолжает разговор в новой фоновой сессии, а прежняя не присылает ни Stop, ни SessionEnd. Он только дописывает в её транскрипт последнюю запись `{"type":"continued-in","continuedInSessionId":"<новая>"}`; процесс в панели при этом жив и показывает уже фоновую сессию. Рядом появлялась пустая сессия «○ простой» с задачей по каталогу запуска: это запасной процесс `claude bg-spare --bg-spare <сокет>`, который Claude Code держит наготове. Он сообщает SessionStart сразу при запуске, а работу может так и не получить. Теперь хук запоминает транскрипт сессии (поле `transcript`), а каждая сверка (`observe::sync`: значок, `disp watch` и окно раз в 2 с, `disp ls` перед выводом) смотрит концы транскриптов открытых сессий Claude Code (`src/handover.rs`). Сессия, транскрипт которой кончается записью `continued-in`, закрывается и убирается из списка (причина `continued`), работа видна в строке новой. Если после этой записи в прежней сессии снова есть ход (`user` или `assistant`), она не трогается. Транскрипт, не изменившийся с прошлой сверки, не перечитывается. В 0.8.019 это проверял хук на первом событии новой сессии; ревью показало, что запись может появиться позже этого события, и тогда прежняя строка оставалась. Второе ревью нашло гонку: сверка читала транскрипт до блокировки, и если за это время сессия получила новый ход, её всё равно закрывали. В 0.8.022 под блокировкой запись сессии сверяется с той, что видела сверка, а конец транскрипта читается заново. SessionStart от запасного процесса пропускается (`under_claude_spare`): строка фоновой сессии появляется с её первым настоящим событием, а запасной процесс без работы в список не попадает. Раздел 15 приёмочного набора проверяет оба случая, запись о передаче в нём появляется после первого события фоновой сессии; на сборке 0.8.019 две его проверки падают.

**Ход ждёт фоновую работу: «◐ в фоне», сборки 0.8.026 и 0.8.027.** В панели 4 Claude Code запустил проверки supremus фоновой командой, ответил «идёт полный прогон…; после него закоммичу» и закончил ответ. Диспетчер показал «✓ ГОТОВО · ф1» и прислал уведомление о конце хода, хотя через четыре минуты, когда команда доработала, Claude Code сам продолжил ход. На конце хода Claude Code передаёт хуку `background_tasks` — всю идущую фоновую работу сессии (`id`, `type`: `shell`, `subagent`, `monitor`, `workflow`…, `status`, `description`, у команд `command`); по описанию в его схеме поле для того и есть, чтобы отличать «сессия закончила» от «сессия ждёт фоновую работу, которая её разбудит». Теперь задачи с типом, кроме агентов (агентов по-прежнему решают их файлы, `agents::waiting_for`), держат ход: сессия остаётся «работает» с отметкой `awaiting`, поле `held` — сколько задач её держит, в «ЧТО» — описание первой. Такой ход — и ход, ждущий фоновых агентов, — показывается новым видом «◐ в фоне» (`View::Background`, синий): в `disp`, панели, окне, меню значка; в сводке он считается среди работающих. По процессам видно и саму команду: «команда 4м: make test»; если процесса агента нет — «ПРЕРВАНА». Продолжение приходит как `UserPromptSubmit` с текстом `<task-notification>…` (`origin: system`): оно продолжает тот же ход — время хода и уведомление считаются от запроса человека — и не подменяет его последний запрос. Без этого итоговое уведомление терялось: доработка шла 53 секунды, меньше порога. Напоминание `idle_prompt`, которое Claude Code шлёт, пока ждёт ввода, ход в фоне не завершает. Фоновая команда, которая сама не кончится (сервер), держит ход не дольше порога молчания (`DISP_STALE_MIN`): потом сверка завершает ход — «готово» и уведомление «в фоне: N». Задачи без типа и число вместо списка (старый вид поля) ход не держат. Раздел 17 приёмочного набора проверяет команду от конца ответа до уведомления за весь ход и сервер; на 0.8.025 падают 10 его проверок. Ревью 0.8.026 нашло, что начало хода сохранялось, только если уведомление о задаче застало ожидание: первое уведомление ожидание снимает, и второе — фоновых задач было две — или уведомление о старой задаче посреди нового запроса человека начинало ход заново, так что итоговое уведомление снова терялось. В 0.8.027 запрос не от человека посреди идущего хода (работает или ждёт) ход продолжает, а без идущего хода начинает новый. Раздел 17 проверяет второе уведомление; на 0.8.026 падают две проверки.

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

**Hooks after an update: `disp install` repairs instead of adding, builds 0.8.028, 0.8.029 and 0.8.030.** A hook holds the canonical path of the program, and `disp install` used to recognise its own hook only by that exact command. Under Nix and Homebrew the path changes with every update, so a second `disp install` added a second set of hooks: while the old program was still there every event was handled twice, Telegram notifications included, and once it was collected every event ran a hook that failed with 127 (PR #24). Now `disp install` reads the command the way a shell would and takes it for its own when it is a plain call `[NAME=value …] <program> hook <agent>`, redirections allowed, whose program is disp. Such a hook gets the current path in place: only the program word changes, so the matcher, the timeout, other keys and the position stay. Disp hooks that repeat one another — the same matcher and the same command apart from the program path, as a run of earlier installs leaves them — are reduced to one. Hooks under different matchers, or with a different `NAME=value` prefix or redirection, are separate on purpose and all stay (in 0.8.028 any second disp hook under a matcher went, so of two hooks writing to different `DISP_STATE_DIR` one was lost). Of the repeats, the most durable one stays: a stable name of this program, then its versioned path, then an earlier install. In 0.8.028 the first one stayed, so a path of an earlier install standing before a stable link was repaired and the link removed; in 0.8.029 the versioned path of the current version standing before the link still won. In both cases the next update left a hook that failed with 127. This is done for every event in the file, not only the ones this version subscribes to. A hook that already reaches this program by a stable name — a link kept by the package manager, the bare name in `PATH`, a path with `~` or `$HOME` — is current and is not touched. A command that only has a disp path among its arguments, several commands in one line, wrappers and commands with substitutions are foreign: they are never changed, and the disp hook is added next to them. The path is quoted when the shell needs it. Two more things in the same place. A settings file that is a symbolic link (stow, a dotfiles repository) stays a link and the text goes to the file behind it; before, the link became a regular file with the mode of its target. When the target cannot be written, as in home-manager's read-only store, nothing changes and the message says where the link leads. And the copy made before a change no longer overwrites the only earlier one: the five most recent copies are kept, `<file>.bak-disp` being the newest and `<file>.1.bak-disp` … `<file>.4.bak-disp` the older ones.

**Агенты, которых запускает сессия, сборки 0.8.021, 0.8.023, 0.8.024 и 0.8.025.** В панели 4 Claude Code закончил ход и ждал двух фоновых агентов («Waiting for 2 background agents to finish»), а диспетчер показывал «✓ ГОТОВО» и пометку `ф2`: самих агентов видно не было, и уведомление о конце хода приходило, хотя работа шла. Теперь сверка (`observe::sync`) собирает у открытых сессий список агентов (`src/agents.rs`, поле `agents`). Claude Code кладёт рядом с транскриптом сессии `<сессия>/subagents/agent-<id>.meta.json`: тип, описание, фоновый ли агент, а по окончании — `"finished": true`; транскрипт агента рядом. Codex пишет журнал дочернего агента как отдельную сессию, в первой строке — `source.subagent.thread_spawn` с `parent_thread_id`, именем (`Newton`) и путём задачи (`/root/errors`) (`observe::codex_children`); проверки Guardian агентами сессии не считаются. Агент без отметки об окончании считается работающим, пока его журнал менялся не дольше порога молчания (`DISP_STALE_MIN`). В списке — агенты текущего хода и те, что ещё работают, не больше 20. Работающие агенты видны строками под сессией в `disp`, в панели (`└ ● general-purpose: Survey wiki · 7м`, не больше четырёх строк и «… ещё агентов: N») и в окне; в подробностях — все, законченные с ✓; в меню значка — работающие. Колонка ПОДЗ считает работающих агентов; `ф` для фоновых задач не показывается, если они и есть эти агенты. На конце хода хук смотрит, не ждёт ли Claude Code своих фоновых агентов (`agents::waiting_for`): тогда сессия остаётся «работает» и уведомления нет — Claude Code сам продолжит ход, когда агенты закончат, и сообщит о конце уже он. Работающие агенты считаются и для порога молчания: дочерние агенты Codex событий в сессию не присылают. Раздел 16 приёмочного набора проверяет фонового агента Claude от конца хода до уведомления и дочернего агента Codex. Ревью 0.8.021 нашло три ошибки, исправлены в 0.8.023. Ход держался и по агенту без отметки об окончании, хотя его «работает» — только догадка по свежести журнала, и если продолжения от Claude Code не было, сессия так и оставалась «работает». Теперь ход держат только фоновые агенты, которым Claude Code ставит отметку `finished`: запущенные инструментом Agent, у них в meta.json есть `toolUseId` (у агентов воркфлоу его нет). Агент без отметки считается законченным и тогда, когда последняя запись его журнала — ответ с `stop_reason: end_turn`. Если ход всё же ждал агентов, они закончили, а Claude Code минуту молчит, ход завершает сверка тем же путём, что Stop: «готово» и уведомление (поле `awaiting` — когда ход начал ждать). Лимит в 20 агентов вытеснял и работающих: теперь он касается только законченных, работающие остаются все. Дочерних агентов Codex искали только с начала хода родителя, и новый ход прятал агента, работающего с прошлого: теперь поиск охватывает и всё окно, в котором агент ещё может считаться работающим. Повторное ревью 0.8.023 нашло, что сверка завершала ход, который Claude Code уже продолжил сам: о начале своего инструмента он не сообщает, и пока, например, шли тесты, минута без хуков выглядела молчанием — приходили «готово» и уведомление. Теперь сверка завершает ход, только если и транскрипт сессии минуту не менялся, и последняя запись разговора в нём — конец ответа, а не вызов инструмента (0.8.024). Раздел 16 проверяет это долгой командой родителя после окончания агента; на 0.8.023 падают две проверки. Проверка 0.8.024 нашла остаток той же ошибки: транскрипт проверялся до блокировки хранилища, а под ней — только запись сессии. Если Claude Code продолжил ход, пока сверка ждала блокировку, запись не менялась (хука о начале команды нет), и устаревшее решение всё равно давало «готово» и уведомление. Теперь под блокировкой заново проверяется всё, на чём основано решение: агенты закончили, транскрипт минуту не менялся и кончается концом ответа (0.8.025). Гонку повторяет модульный тест, а на собранном бинарнике её воспроизводит скрипт, который держит блокировку и дописывает транскрипт, пока `disp ls` её ждёт: 0.8.024 даёт `done` и уведомление, 0.8.025 — `working` без уведомления.

**Молчащие сессии: проверка процессов, сборка 0.8.004.** Статус «тихо» был догадкой: сессия числится работающей, а событий нет 30 минут. Так выглядели и долгая команда (тесты в контейнере), и зависший агент, и агент, которого закрыли без события конца. Теперь для такой сессии `disp` смотрит процессы (`src/procs.rs`):

- **Идёт команда агента** — строка остаётся «● работает», в «ЧТО» видно команду и сколько она идёт: «команда 42м: pytest -q». Команда Claude Code — оболочка, запущенная самим `claude`; в её окружении `CLAUDE_CODE_SESSION_ID` и `CLAUDE_PID`. Серверы MCP получают ту же переменную, но они не оболочки. Команды интерфейса Codex 0.169 запускает не окно сессии, а общий фоновый процесс `codex app-server` через свою песочницу (`codex-linux-sandbox`, `bwrap`); с сессией их связывает `CODEX_THREAD_ID` в окружении.
- **No agent process**: "x LOST" marked "agent closed"; `disp ok` removes such a row without `-f`. The hook keeps the process of Claude Code in the `process` field (its number and start time, so another process under the same number is not taken for it) when the `CLAUDE_CODE_SESSION_ID` of the hook matches the session. Codex is alive while a process of its window is in the directory the session works in or in the one Codex was started in (`Session::root`), and in the session's zellij pane by the environment of that process (`ZELLIJ_SESSION_NAME`, `ZELLIJ_PANE_ID`): several panes may run Codex in one directory. This is checked only for sessions in zellij. The window keeps the directory it was started in while the hooks name the one the agent works in: before 0.8.037 an agent reviewing in a fresh clone under `/tmp` was taken for closed.
- **Агент жив, команд нет** — «? завис», считается в «ждут тебя» и подсвечен, как строки, требующие человека.
- **Проверить нельзя** (Gemini, Codex в VS Code, записи без процесса) — «? молчит»; счётчик в шапке называется «молчат».

Результат проверки держится 30 секунд: обход `/proc` занимает миллисекунды, а панель перечитывает сессии каждую секунду. Проверено модульными тестами на поддельном `/proc`, приёмочным разделом 14 (процесс агента изображает `sleep`) и на живых процессах: копия настоящего состояния со временем на 31 минуту вперёд показала эту сессию Claude Code как «работает · команда 31м», окно Codex в zellij — «завис», сессию Codex без окна — «ПРЕРВАНА · агент закрыт». Где Codex запускает команды и что в их окружении, проверено на настоящем Codex 0.169 в отдельной сессии zellij.

Bash-версия 0.1.0 процессов не смотрит и в приёмочном наборе проваливает 10 проверок: «сводка», «но видна с -a», «молчит» и все семь проверок раздела 14.

**Надписи и ответ агенту, версия 0.8.0.** Слово «принять» значило «результат посмотрел, убери строку», а рядом со строкой `! ЖДЁТ` читалось как ответ «да» на вопрос агента. Теперь словарь такой:

- **готово** — сводка вместо «не принято»: столько строк `✓ ГОТОВО`, которые ты ещё не убрал;
- **убрать** (`x` в панели, `disp ok` в командной строке) — результат посмотрел, строка уходит из списка; пометка у таких строк в `disp ls -a` — `[убрано]`;
- **принять** (`a` в панели) — ответить агенту вариантом по умолчанию.

Поле `accepted` в файлах сессий осталось прежним — это формат данных, а значит оно «убрано из списка». Bash-версия 0.1.0 печатает старые надписи и в приёмочном наборе проваливает ровно две проверки: «сводка» и «но видна с -a».

То же из командной строки — `disp yes <id>`: она отвечает ровно одной сессии и отказывается, если под запрос подходит несколько. Ею проверен Codex: пока шла проверка, у тебя в `dev#3` ждал разрешения настоящий Codex, и нажимать `a` в общем списке рядом с ним было бы рискованно.

Как работает «принять»: панель перечитывает запись сессии, и если агент всё ещё ждёт, нажимает Enter в его панели командой `zellij action write -p terminal_N 13` (`panes::approve` в `src/panes.rs`). Проверено вживую в отдельной сессии zellij 2026-11-15:

- Claude Code 2.1.325: в вопросе о разрешении команды подсвечен «1. Yes», `a` в `disp watch` выбрал его, команда выполнилась, строка перешла в «готово»;
- Codex 0.169: в вопросе подсвечен «1. Yes, proceed (y)», Enter выбрал его.

Ограничения: Enter выбирает вариант по умолчанию, а он не всегда «да». Так, вопрос Claude Code о доверии к каталогу по умолчанию предлагает «No, exit», но он задаётся при запуске, до хуков, и как «ждёт» в списке не появляется. В твоих настройках Claude Code разрешён весь `Bash`, поэтому он спрашивает редко; Codex с песочницей — чаще.

Попутно нашлась и исправлена ошибка места у Codex. Codex 0.169 исполняет хуки своим фоновым процессом `codex app-server`, общим для всех сессий; у того окружение панели, из которой он однажды запустился. Поэтому у любой сессии Codex место записывалось как эта панель (у тебя `zellij:dev#3`), и «перейти», «принять» и подписи панелей били бы мимо. Теперь хук распознаёт, что запущен фоновым процессом (по предкам в `/proc`), и берёт место из окружения процесса интерфейса Codex с тем же рабочим каталогом (`under_codex_daemon`, `codex_place` в `src/detect.rs`). Если таких интерфейсов несколько в разных местах и выбрать нельзя, место — «?», и «принять» с «перейти» отказывают, а не нажимают Enter наугад.

**Графическая оболочка, ветка `gui`, disp-gui 0.1.0.** Опыт: то же, что `disp watch`, но обычным окном Wayland на Slint, а в панели терминала — через term-everything из соседнего каталога `../term-everything`. Ядро диспетчера вынесено в библиотеку (`src/lib.rs`), оболочка — отдельный пакет `gui/` в той же рабочей области. Её тяжёлые зависимости не попадают в `disp`, которую хуки запускают на каждое событие: `cargo build` в корне по-прежнему собирает только `disp`. Оболочка собирается командой `make gui` (минуты полторы, программа около 15 МБ) и ставится командой `make install-gui`.

- `disp gui` в панели терминала, который сообщает свой размер в пикселях, запускает `term-everything --virtual-monitor-size <панель> -- disp-gui`; с ключом `--window` или без терминала открывает обычное окно. Пути задаются `DISP_GUI_BIN` и `DISP_TERM_EVERYTHING`, по умолчанию берутся из `PATH`, а `disp-gui` ищется и рядом с `disp`.
- В окне: счётчики, список карточками (статус плашкой, задача, название, агент, место, возраст), ленты времени справа (с ширины окна 620 логических пикселей), подробности с кнопками «Принять», «Перейти», «Назвать». Клавиши те же, что в `disp watch`; щелчок выбирает строку, двойной щелчок переходит в панель агента. Логика общая с текстовой панелью: приёмка, название, переход, подробности, сортировка.
- Рендерер программный (`renderer-software`): term-everything не даёт программам видеокарту.
- В простое окно перерисовывается раз в минуту (часы без секунд, возраст меньше минуты — «<1м»), с открытыми подробностями — раз в секунду: в панели каждая перерисовка — целый кадр через zellij. Проверено подсчётом кадров: за 15 секунд простоя — один, с подробностями — двенадцать за двенадцать секунд.

Что мешает в term-everything 0.7.6 и как это исправить. Нашлись три ошибки; правки к ним (`seat-version.patch`, `pixel-order.patch`, `idle-frames.patch`) применяются поверх пяти уже существующих:

- **Мышь не работает** в программах на winit и smithay-client-toolkit, к которым относится Slint. Объект мыши получает версию протокола 1 вместо версии, с которой программа подключила `wl_seat`, поэтому событие `wl_pointer.frame` не посылается, а такие программы копят события мыши до него. По трассировке протокола (`WAYLAND_DEBUG=1`): движения и нажатия доходят, `frame` — ни разу. Клавиатура работает.
- **Красный и синий поменяны местами** у всех программ на хосте с Wayland: кадр собирается из буферов `argb8888` (в памяти это BGRA), а term-everything в режиме Kitty считает его RGBA. Проверено окном GTK с полосами чистых цветов. Пока правки нет, `disp gui` выставляет `TERM_EVERYTHING_PIXEL_TYPE=BGRA8`, но тогда кадры идут медленным путём через chafa, мимо быстрого из `kitty-frames.patch`.
- **Треть ядра в простое.** Кадр всего экрана собирается 60 раз в секунду, даже когда ни одно окно не менялось и в терминал ничего не уходит. Замер: 32–34% ядра на term-everything и с приостановленной оболочкой, и с работающей; у самой `disp-gui` — около 1%.

Правки применяются к чистым исходникам по порядку, как в README term-everything. Собрано 2026-11-15 в docker, как там же описано, и проверено в отдельной сессии zellij с поддельным терминалом:

- цвета: окно GTK с полосами чистых цветов без всяких подсказок показывает красный, зелёный и синий на своих местах;
- мышь: наведение подсвечивает строку оболочки, щелчок её выбирает, двойной щелчок переходит к агенту (на строке из vscode — сообщение «эта сессия не в zellij»);
- нагрузка в простое на окне 1200×740: 3,4% ядра вместо 32–34%; около 17 мс процессора на кадр;
- кадры идут быстрым путём из `kitty-frames.patch`: сжатые, под одним номером, без растяжения терминалом (заголовок `a=T,i=1,f=32,o=z,…,C=1,q=2`) — и с подсказкой `TERM_EVERYTHING_PIXEL_TYPE=BGRA8`, и без неё.

Под рамкой уведомлений zellij в правом верхнем углу картинка не рисуется: zellij сам вырезает это место.

**Задача по проекту, над которым работает агент, версия 0.7.0.** Агент, запущенный в общем каталоге вроде `~/projects/tools`, теперь называется по подкаталогу, в который пишет файлы (`model_dispatcher`), а не по каталогу запуска (`written_path` и `project_dir` в `src/detect.rs`, поле `project` в записи сессии). На настоящих Claude Code 2.1.325 и Codex 0.168 проверено, в каком виде приходит путь: `tool_input.file_path` у `Write` и `Edit`, текст правки в `tool_input.command` у `apply_patch`. Запись через команды оболочки (Codex часто пишет файлы скриптом на Python) не распознаётся: по команде не понять, читали файл или писали. Поиск репозитория, как у git, не поднимается выше `GIT_CEILING_DIRECTORIES`.

**Задача по каталогу запуска, версия 0.6.1.** Раньше колонка «ЗАДАЧА» определялась по текущему каталогу из события и менялась, когда агент переходил в другой каталог: в списке появлялись `tui` и `scratchpad`. Теперь каталог запуска хранится в сессии (`root`), задача и ветка определяются по нему (`launch_dir` в `src/detect.rs`). Запись прежней версии, где `root` нет, исправляется на первом же событии, не дожидаясь промпта, а у молчащих сессий — при запуске панели или командой `disp repair`: каталог запуска сессии Claude Code находится по её транскрипту (`~/.claude/projects/<проект>/<id>.jsonl`). На настоящем Claude Code 2.1.325 проверено: `CLAUDE_PROJECT_DIR` приходит хуку и не меняется после `cd`, а `cwd` в данных события меняется. Тесты — `tests/task_name.rs`.

В версии 0.6.2 длинное имя задачи сжимается (не уже 12 знакомест), прежде чем из таблицы пропадут колонки «ID» и «ГДЕ»: номер панели нужнее хвоста имени.

**Сортировка и выделение, версия 0.6.0.** Порядок по статусу изменён: требующие человека, работающие, простаивающие, готовые (`View` в `src/model.rs`); он общий для `disp ls` и панели. В панели клавиши `s` и `S` сортируют список по агенту, задаче, месту и возрасту (`sort_rows` в `src/board.rs`); место сортируется по номеру панели как по числу. Строки, требующие человека, залиты фоном, выбор показывает отметка слева. Проверено модульными тестами и в отдельной сессии zellij.

**Подписи панелей zellij, версия 0.5.0.** Номера панелей в zellij идут в порядке создания, а не по расположению, поэтому по колонке «ГДЕ» (`zellij:dev#4`) панель глазами не найти. С `DISP_PANE_LABEL=1` в настройках диспетчер ставит этот номер на саму панель: её имя становится `#4 Название сессии` (`src/panes.rs`).

- Подпись ставит хук отдельным процессом `zellij action rename-pane`, которого не ждёт: на границах хода и когда изменилось название. На событиях инструментов zellij не вызывается. При закрытии сессии подпись снимается (`undo-rename-pane`), и в заголовок панели возвращается то, что ставит программа.
- `disp label` подписывает панели всех открытых сессий сразу; у сессии без названия берёт его из заголовка панели. `disp unlabel` снимает подписи диспетчера со всех панелей.
- Имя панели заменяет заголовок, который ставит программа, в том числе в `zellij action list-panes`. Поэтому название сессии Codex теперь берётся из его списка сессий `~/.codex/session_index.jsonl` (поле `thread_name`), а заголовок панели — запасной источник; подпись диспетчера за название от агента не принимается.
- Подписываются только панели с сессиями агентов, о которых диспетчер знает. Сессия, запущенная до подключения хуков, появится после перезапуска агента.

Проверено: модульные тесты, тесты с поддельным zellij (`tests/pane_labels.rs`) и вживую в сессии `dev` — командой `disp label` и событиями хука, поданными вручную с отдельным каталогом состояния: промпт поставил подпись на панель, закрытие сессии вернуло заголовок программы. На событиях настоящего агента смена подписи ещё не наблюдалась.

**Этап 3 (лента времени) готов, версия 0.4.0.** Клавиша `t` в панели заменяет колонку «ЧТО» лентой времени по каждой сессии; `+` и `-` меняют окно от 30 минут до суток. Лента строится по `events.jsonl` (`src/timeline.rs`). Высота полосы показывает важность: ожидание человека и сбой — самые высокие (жёлтый, красный), работа — средняя (голубой), молчание — такая же сиреневая, готовый и не принятый результат — узкая зелёная, простой — тонкая серая линия. У принятой сессии лента обрывается в момент приёмки.

Рисуется лента двумя способами (`src/tui/gfx.rs`, `src/tui/view.rs`):

- **Картинками** по протоколу Kitty graphics, как в term-gfx: на каждую строку — своя картинка RGBA с прозрачным фоном, шириной в ленту и высотой в одно знакоместо. При запуске панель спрашивает терминал, знает ли он протокол, и берёт размер знакоместа в пикселях. Картинка отправляется заново, только когда изменилась; окно сдвигается целыми пикселями, поэтому при окне три часа это раз в полминуты.
- **Символами** (`━` и `─` в цвете статуса), если терминал протокола не знает или не сообщает размер в пикселях. `DISP_GFX=0` в настройках включает этот режим принудительно, `DISP_GFX=1` — картинки без вопроса к терминалу.

Как это проверено. Экрана я не вижу, поэтому собран поддельный терминал (`dev/faketerm.py`): клиент zellij в псевдотерминале, который отвечает на запросы как терминал с протоколом и пишет в файл всё, что zellij ему присылает; `dev/shots.py` собирает из этого журнала PNG с картинками на их местах. Так проверено в отдельной сессии zellij 0.46: zellij сам декодирует картинки и размещает их заново, обрезая по границам панели и вокруг плавающих панелей; прозрачность сохраняется; текст и стирание строки поверх картинки её не удаляют; картинка с тем же номером заменяет прежнюю; при выходе из панели и при выключении ленты картинки удаляются. Ленты стоят на строках своих сессий в таблице и в карточках, а на настоящем состоянии совпадают с журналом. Не проверено: как это выглядит в Ghostty — цвета на прозрачном фоне, нет ли мигания при замене картинок, ровно ли лента стоит относительно текста.

**Этап 2 (панель) готов, версия 0.3.0.** `disp watch` — панель на ratatui: выбор строки, подробности, приёмка с подтверждением для работающих сессий, название, журнал, переход в панель агента (`zellij action focus-pane-id terminal_N`). Клавиши — в разделе «Панель и уведомления». Код панели — `src/tui/`, общие с командами правила отбора и приёмки — `src/board.rs`. Проверено модульными тестами (отрисовка в память при ширине 50, 60, 80 и 110 колонок, разбор клавиш) и вживую в отдельной сессии zellij на тестовом состоянии: таблица (140 колонок) и карточки (50 колонок), все действия из таблицы клавиш, обновление при изменении файлов, выход по `q` и по SIGTERM с восстановлением терминала. Не проверено: переход `g` в панель на другой вкладке и вид панели рядом с настоящими агентами — это видно только на живом экране. Сборка, проверка и установка: `make`, `make test`, `make install` (ставит в `~/.local/bin/disp` переименованием, хуки не прерываются). Дальше: этап 3 — графика.

Идея ложится на эту схему без переделок: панель — второй читатель тех же файлов, хуки трогать не нужно.

Контракт данных, на который панель может опираться:

- `~/.local/state/disp/sessions/<агент>-<session_id>.json` — одна строка JSON на сессию. Поля: `agent`, `session_id`, `cwd` (текущий каталог), `root` (каталог запуска), `project` (каталог проекта, если он глубже каталога запуска), `task`, `branch`, `where`, `status` (`idle`, `working`, `waiting`, `done`, `error`), `detail`, `title`, `tsrc` (откуда название: `agent` — от самого агента, `name` — задано через `disp name`, нет поля — из первого промпта), `last_prompt`, `last_reply`, `started`, `updated`, `turn_started`, `done_at`, `ended`, `end_reason`, `accepted`, `subtasks` (`{id: {s: текст, d: готово}}`), `subagents`, `bg`. Времена — unix-секунды.
- `events.jsonl` — журнал смен статуса: `ts`, `agent`, `sid`, `task`, `where`, `from`, `to`.
- `disp ls --json` — то же плюс вычисленные `sid` (короткий id) и `view` (`wait`, `err`, `lost`, `done`, `quiet`, `work`, `idle`).
- Запись атомарная (временный файл и rename), читать можно в любой момент. Панель пять раз в секунду сверяет имена, время изменения и размер файлов в каталоге сессий и перечитывает их только при изменении; отдельная подписка через inotify не понадобилась.
- Действия панель выполняет тем же кодом, что `disp ok` и `disp name`: под общей блокировкой перечитывает файл сессии и пишет в него.

Что рисовать пикселями, а что оставить текстом:

- **Текстом** (ratatui): сама таблица. Имена задач и статусы должны читаться при любом размере панели.
- **Пикселями** (тем же протоколом, что в term-gfx): лента времени по каждой сессии за последние часы из `events.jsonl` — цветные отрезки «работает / ждёт / готово». По ней сразу видно, кто сколько простоял в ожидании тебя. Туда же кольца прогресса подзадач и пульсация ждущих строк.
- **Запасной режим** псевдографикой (блоки, Брайль), когда графический протокол недоступен.

Лента времени и запасной режим сделаны (этап 3, выше). Кольца подзадач и пульсация ждущих строк — нет.

Перерисовывать только при изменении файлов: 131 кадр в секунду здесь не нужен.

Делать это стоит на твоей машине, рядом с term-gfx: графику в панели zellij надо видеть глазами, из облака я её проверить не могу.

### Остальное

- `disp go <id>` — переход в панель сессии из командной строки. В панели это уже делает клавиша `g` (`zellij action focus-pane-id terminal_N`); осталось вынести в отдельную команду.
- Подзадачи Codex: смотреть в `payloads.tsv`, приходит ли PostToolUse на обновление плана.
- Реестр задач поверх сессий (Backlog.md) — когда понадобится видеть работу вне агентов.

## Источники

- [Claude Code: справочник по хукам](https://code.claude.com/docs/en/hooks.md)
- [Gemini CLI: справочник по хукам](https://geminicli.com/docs/hooks/reference/)
- [Codex CLI: хуки после GA (сторонний разбор)](https://codex.danielvaughan.com/2026/05/25/codex-cli-hooks-after-ga-event-model-trust-verification-production-patterns/)
- [Codex: официальная страница хуков](https://developers.openai.com/codex/hooks) (перенаправляет на [learn.chatgpt.com/docs/hooks](https://learn.chatgpt.com/docs/hooks))

## Приложение A. Скрипт `disp`

```bash title="disp"
#!/usr/bin/env bash
# disp — диспетчер сессий AI-агентов (Claude Code, Codex CLI, Gemini CLI).
#
# Хуки агентов вызывают `disp hook <agent>`, скрипт ведёт по одному JSON-файлу
# на сессию и показывает общую таблицу: что работает, что ждёт тебя,
# что закончено и ещё не принято.
#
# Нужны: bash 4+, jq. Желательны: flock, git, notify-send, curl.
# Состояние:  ${XDG_STATE_HOME:-~/.local/state}/disp/
# Настройки:  ${XDG_CONFIG_HOME:-~/.config}/disp/env   (строки KEY=VALUE)

set -u
VERSION="0.1.0"
STATE_DIR="${DISP_STATE_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/disp}"
SESS_DIR="$STATE_DIR/sessions"
CONF_FILE="${DISP_CONFIG:-${XDG_CONFIG_HOME:-$HOME/.config}/disp/env}"

now_ts() { printf '%s' "${DISP_NOW:-$(date +%s)}"; }

# Читаем только известные ключи; файл не исполняется как shell.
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

# Краткое название сессии, которое агент придумал сам. Claude Code пишет его в транскрипт
# (записи ai-title, после /rename — custom-title). У остальных агентов берём заголовок
# панели zellij: Codex ставит туда «тема | проект».
agent_title() { # agent_title <agent> <transcript_path> <full|fast> <имя каталога>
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
  # Убираем спиннер в начале и « | проект» в конце; заголовок оболочки (user@host:путь),
  # имя агента и имя каталога названием задачи не считаем.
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
  # В Telegram уходит только строка статуса: имя задачи, агент, место. Без текста промптов.
  if [ -n "${DISP_TG_TOKEN:-}" ] && [ -n "${DISP_TG_CHAT:-}" ] && command -v curl >/dev/null 2>&1; then
    (printf 'url = "https://api.telegram.org/bot%s/sendMessage"\n' "$DISP_TG_TOKEN" |
      curl -sS --max-time 8 -o /dev/null -K - \
        --data-urlencode "chat_id=${DISP_TG_CHAT}" \
        --data-urlencode "text=${text}" >/dev/null 2>&1 &)
  fi
}

# Переход состояния. stdin: payload хука. Вывод, три строки JSON:
# новое состояние, уведомление (или null), запись журнала (или null).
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
     # Ход прерван пользователем (Codex: Interrupt). Он сам у клавиатуры, уведомление не нужно,
     # но строка остаётся в списке до явной приёмки.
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

  # Название, которое агент дал сессии сам. События инструментов самые частые, поэтому на них
  # ищем название, только пока оно ещё не найдено и строка не названа вручную.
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
  # Битый файл состояния или битый payload: начинаем строку заново с пустого payload.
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
  # Что бы ни случилось внутри, агенту возвращаем 0 и ничего не печатаем
  # (Gemini CLI ждёт на stdout JSON, ему отдаём пустой объект).
  (hook_main "$agent" "$ev_arg" "$payload") >>"$STATE_DIR/hook.log" 2>&1
  [ "$agent" = gemini ] && printf '{}\n'
  exit 0
}

# ---------------------------------------------------------------- вывод -----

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

# Список файлов сессий, подходящих под селектор.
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

edit_file() { # edit_file <file> <jq-фильтр> [доп. аргументы jq]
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
      # Активную сессию принять нельзя: она исчезла бы из списка, пока ещё работает или ждёт тебя.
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

# Идемпотентно подключает хуки к настройкам агента: добавляет только недостающие записи,
# чужие хуки и остальные ключи не трогает, перед записью делает копию <файл>.bak-disp.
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

## Приложение B. Тесты

```bash title="test.sh"
#!/usr/bin/env bash
# Тесты disp на симулированных событиях хуков. Запуск: ./test.sh [путь к disp]
set -u
DISP="${1:-$(dirname "$(readlink -f "$0")")/disp}"
T="$(mktemp -d)"
export DISP_STATE_DIR="$T/state" DISP_CONFIG="$T/env" DISP_DESKTOP=0 DISP_COLOR=0 COLUMNS=140
export DISP_PANE_TITLE=0   # настоящий zellij в тестах не опрашиваем; раздел 12 подставляет свой
export DISP_CONTAINERS=0   # агенты в контейнерах этой машины в тестовый список не попадают
export DISP_LANG=ru   # ожидания написаны по-русски; другие языки проверяет раздел 5
export CODEX_HOME="$T/codex"   # дочерних агентов Codex ищем в тестовом каталоге, не в настоящем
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
check() { # check <описание> <ожидание> <факт>
  if [ "$2" = "$3" ]; then ok "$1"; else no "$1" "ожидалось [$2], получено [$3]"; fi
}
has() { # has <описание> <подстрока> <текст>
  case "$3" in *"$2"*) ok "$1" ;; *) no "$1" "нет [$2] в: $3" ;; esac
}
hasnt() {
  case "$3" in *"$2"*) no "$1" "лишнее [$2] в: $3" ;; *) ok "$1" ;; esac
}
field() { jq -r "$2" "$DISP_STATE_DIR/sessions/$1.json" 2>/dev/null; }
settle() { sleep 0.3; }

# Рабочие каталоги: два worktree-подобных репозитория.
mkdir -p "$T/nbx-142" "$T/site-31"
git -C "$T/nbx-142" init -q -b nbx-142 2>/dev/null
git -C "$T/site-31" init -q -b main 2>/dev/null

CA="aaaaaaaa-1111-4111-8111-00000000a1b2"   # Claude, задача nbx-142
CB="019a0000-0000-7000-8000-0000000c0de1"   # Codex,  задача nbx-142 (UUIDv7: общий префикс)
CC="019a0000-0000-7000-8000-0000000c0de2"   # Codex,  задача site-31
GD="gemini-session-d4"                       # Gemini, задача site-31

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
# Codex из VS Code: хуки исполняет сервер расширения, окна терминала у сессии нет. Место —
# vscode, даже если редактор запущен из панели zellij и её переменные достались серверу.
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
# bash-версию запускаем через bash по полному пути, скомпилированную — напрямую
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
# Хук Claude Code получает CLAUDE_PID и CLAUDE_CODE_SESSION_ID и запоминает процесс агента,
# если номер сессии совпал. Процесс агента здесь изображает обычный sleep.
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

echo "== 15. Claude: сессия ушла в фон"
# Claude Code продолжает разговор в новой фоновой сессии, а в транскрипт прежней дописывает
# continued-in. Ни Stop, ни SessionEnd прежняя сессия не присылает, а когда появится запись
# относительно событий новой сессии, не определено: здесь — позже первого из них.
export DISP_NOW=21000
CP="dddddddd-4444-4444-8444-0000000b0a11"   # прежняя, в панели
CN="eeeeeeee-5555-4555-8555-0000000b0a12"   # фоновая, в ней разговор продолжен
CS="ffffffff-6666-4666-8666-0000000b0a13"   # запасной процесс, так и не получивший работы
TR="$T/claude-projects/-w"
mkdir -p "$TR"
printf '%s\n' "{\"type\":\"user\",\"cwd\":\"$T/site-31\"}" >"$TR/$CP.jsonl"
ev claude "{\"session_id\":\"$CP\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$TR/$CP.jsonl\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Поправь иконку\"}" "${Z[@]}"
spare() { # spare <json>: хук под запасным процессом Claude Code (claude bg-spare --bg-spare …)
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
# Claude Code: на каждого субагента meta.json рядом с транскриптом. Агентам инструмента
# Agent (у них есть toolUseId) по окончании ставится "finished".
export DISP_NOW=22000
CA2="abababab-7777-4777-8777-0000000a9e01"
TA="$TR/$CA2/subagents"
mkdir -p "$TA"
printf '%s\n' "{\"type\":\"user\",\"cwd\":\"$T/site-31\"}" >"$TR/$CA2.jsonl"
stop2() { # stop2 <DISP_NOW>: конец хода сессии CA2
  DISP_NOW="$1" ev claude "{\"session_id\":\"$CA2\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$TR/$CA2.jsonl\",\"hook_event_name\":\"Stop\",\"last_assistant_message\":\"Готово\"}" "${Z[@]}"
}
prompt2() { # prompt2 <DISP_NOW>: новый ход сессии CA2
  DISP_NOW="$1" ev claude "{\"session_id\":\"$CA2\",\"cwd\":\"$T/site-31\",\"transcript_path\":\"$TR/$CA2.jsonl\",\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"Опиши виджеты\"}" "${Z[@]}"
}
agent2() { # agent2 <id> <meta.json> <последняя запись журнала>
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
# Агенту воркфлоу отметку не ставят: что он работает — только догадка, ход по ней не держим.
prompt2 23000
agent2 w1 '{"agentType":"general-purpose","name":"/code-review 61","requestShape":"background"}' "$TOOLREC"
stop2 23300
check "агент без отметки об окончании ход не держит" "done" "$(field "claude-$CA2" .status)"
# Ход ждал агента, агент закончил, а Claude Code молчит: ход завершает сверка.
prompt2 24000
agent2 a3 '{"agentType":"Explore","description":"Find icons","requestShape":"background","toolUseId":"toolu_3"}' "$TOOLREC"
printf '%s\n' "$ENDREC" >>"$TR/$CA2.jsonl"
stop2 24300
check "второй ход ждёт агента" "working" "$(field "claude-$CA2" .status)"
agent2 a3 '{"agentType":"Explore","description":"Find icons","requestShape":"background","toolUseId":"toolu_3","finished":true}' "$ENDREC"
# Claude Code продолжил ход сам и запустил долгую команду: хуков нет, пока она не доработает.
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
# Codex: журнал дочернего агента ссылается на родительскую сессию.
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

echo "== 17. Claude: ход ждёт фоновую команду"
# Claude Code перечисляет на конце хода фоновые задачи: когда они кончатся, он сам продолжит
# ход уведомлением о задаче. Пока ход ждёт, он не окончен.
export DISP_NOW=26000
CB3="abababab-8888-4888-8888-0000000b9f03"
printf '%s\n' "{\"type\":\"user\",\"cwd\":\"$T/site-31\"}" "$ENDREC" >"$TR/$CB3.jsonl"
ev3() { # ev3 <DISP_NOW> <событие> <поля JSON>: событие сессии CB3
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
# Фоновых задач было две: о второй уведомление приходит, пока Claude Code ещё отвечает.
ev3 26870 UserPromptSubmit '"prompt":"<task-notification> <task-id>b3k9</task-id> <status>completed</status> </task-notification>","origin":"system"'
check "второе уведомление о задаче — тот же ход" "26000" "$(field "claude-$CB3" .turn_started)"
ev3 26900 Stop '"last_assistant_message":"Закоммитил","background_tasks":[]'
settle
check "ход окончен" "done" "$(field "claude-$CB3" .status)"
has "уведомление — за весь ход" "закончил ход (15м)" "$(tail -n 1 "$NOTES")"
# Сервер в фоне не кончится: ход, ждущий дольше порога молчания, окончен сверкой.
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
  started=$(date +%s%N)
  DISP_NOW=31500 DISP_STALE_MIN=1 sweep
  took=$((($(date +%s%N) - started) / 1000000))
  check "agy: zellij не отвечает — сверка ждёт его один раз, панель другого прочитана, ход не окончен" \
    "true/waiting/working" \
    "$([ "$took" -lt 3500 ] && echo true)/$(field "agy-0c1d2e3f-0000-4000-8000-00000000a703" .status)/$(field "agy-0c1d2e3f-0000-4000-8000-00000000a702" .status)"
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

echo
echo "итого: ok=$pass fail=$fail"
rm -rf "$T" "$VS"
[ "$fail" -eq 0 ]
```
