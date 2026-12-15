#!/bin/sh
# The last step of `make install`. Run: sh drain.sh [<seconds to wait> [<proc directory>]],
# 10 and /proc unless given.
#
# A process of disp that was already running when the program was replaced goes on with the
# old version, and one of 0.8.041 or earlier may write a session record in a way the new
# version does not see coming. `disp say` could then type to an agent that has just begun a
# turn, or into a session that has just been closed.
#
# - A hook lives for a few seconds at most, so this waits until every hook that runs now is
#   gone. It ends with an error when one stays, and also when it cannot tell.
# - A panel, a tray icon or a window lives until its user closes it, so this only names
#   those that run now.
set -u
WAIT="${1:-10}"
PROC="${2:-/proc}"

# The command line of a hook, `<program> hook <agent> [<event>]`. The program may be a link
# to disp with any name, in a directory with a blank in its name.
HOOK='(^|/)disp hook [^ ]+( [^ ]+)?$|[^ ] hook (claude|codex|gemini|agy|antigravity)( [^ ]+)?$'

# The processes of this user as `<pid> <column>`, the column being one that ps knows. Fails
# when ps does, or when its list is not whole: this script must be in it.
processes() { # processes <column>
  listing=$(ps -A -ww -o pid= -o uid= -o "$1=" 2>/dev/null) || return 1
  printf '%s\n' "$listing" | awk -v me="$(id -u)" -v self="$$" '
    $1 == self { whole = 1 }
    $2 == me { pid = $1; sub(/^ *[0-9]+ +[0-9]+ +/, ""); sub(/ +$/, ""); print pid, $0 }
    END { exit !whole }'
}

# The hooks that run now, a pid on each line.
hooks() {
  mine=$(processes args) || return 1
  printf '%s\n' "$mine" | awk -v hook="$HOOK" '
    { pid = $1; sub(/^[0-9]+ /, ""); if ($0 ~ hook) print pid }'
}

# The panels, tray icons and windows that run now, as `<program> (<pid>)`.
#
# A program may have been started by a link with any name, so it is known by its executable,
# which Linux tells, also of one that has been replaced since. Where it cannot be read, the
# name that ps gives has to do, with its path on macOS.
observers() {
  mine=$(processes comm) || return 1
  printf '%s\n' "$mine" | while read -r pid name; do
    exe=$(readlink "$PROC/$pid/exe" 2>/dev/null) && name=${exe%" (deleted)"}
    name=${name##*/}
    case $name in
      disp | disp-tray | disp-gui) ;;
      *) continue ;;
    esac
    # A hook that has come since is neither, and it may be gone already.
    line=$(ps -ww -p "$pid" -o args= 2>/dev/null) || continue
    printf '%s\n' "$line" | grep -Eq "$HOOK" || printf '%s (%s)\n' "$name" "$pid"
  done
}

one_line() { printf '%s\n' "$1" | paste -sd' ' -; }

unknown() {
  echo "cannot tell whether hooks of the previous version still run: ps does not list the processes" >&2
  echo "do not use disp say until they are gone; a hook lives for a few seconds" >&2
  exit 1
}

left=$(hooks) || unknown
until=$(($(date +%s) + WAIT))
while [ -n "$left" ]; do
  if [ "$(date +%s)" -ge "$until" ]; then
    echo "hooks of the previous version still run, processes: $(one_line "$left")" >&2
    echo "do not use disp say until they are gone" >&2
    exit 1
  fi
  sleep 0.1
  now=$(hooks) || unknown
  # Those that came since run the new version.
  left=$(for pid in $left; do printf '%s\n' "$now" | grep -x "$pid"; done)
done

old=$(observers) || unknown
if [ -n "$old" ]; then
  echo "still running with the version they were started with: $(one_line "$old")" >&2
  echo "restart them before using disp say: one of 0.8.041 or earlier may close a session while it types" >&2
fi
if [ ! -L "$PROC/self/exe" ]; then
  echo "this system does not tell which program a process runs: a panel, a tray icon or a window" >&2
  echo "started by a link with another name is not named here, restart it too" >&2
fi
exit 0
