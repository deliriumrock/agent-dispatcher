#!/usr/bin/env python3
"""Check: `disp watch` exits when its terminal goes away, and does not spin idle.

Two cases. The terminal is the controlling one: the kernel sends the panel SIGHUP. The terminal
is not the controlling one (the panel runs in its own session): there is no signal, and the
terminal watchdog makes it exit. Before 0.8.005 the panel got stuck reading keys in both cases
and took a whole CPU core.

Usage: dev/hangup.py <disp> <state-dir> <settings-file>
Exit code 0 if the panel exited in both cases.
"""
import os
import pty
import subprocess
import sys
import time

LIMIT_SEC = 6.0


def cpu_sec(pid: int) -> float:
    """CPU time of the process in seconds."""
    with open(f"/proc/{pid}/stat") as stat:
        fields = stat.read().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")


def drain(fd: int, seconds: float) -> None:
    """Reads the panel's output while it draws."""
    os.set_blocking(fd, False)
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            os.read(fd, 1 << 16)
        except BlockingIOError:
            time.sleep(0.05)
        except OSError:
            return


def wait_exit(pid: int, poll) -> str:
    """Waits for the panel to exit and describes the outcome."""
    before = cpu_sec(pid)
    start = time.monotonic()
    while time.monotonic() - start < LIMIT_SEC:
        code = poll()
        if code is not None:
            return f"ok: вышла через {time.monotonic() - start:.1f} с, код {code}"
        time.sleep(0.1)
    used = cpu_sec(pid) - before
    os.kill(pid, 9)
    return f"FAIL: не вышла за {LIMIT_SEC:.0f} с, процессор {used / LIMIT_SEC * 100:.0f}% ядра"


def main() -> int:
    disp, state, conf = sys.argv[1:4]
    # DISP_TRAY=0: the panel must not show an icon in the desktop tray.
    env = dict(
        os.environ, DISP_STATE_DIR=state, DISP_CONFIG=conf, DISP_TRAY="0", TERM="xterm-256color"
    )
    for key in ("ZELLIJ", "ZELLIJ_SESSION_NAME", "ZELLIJ_PANE_ID"):
        env.pop(key, None)

    # The controlling terminal: when it closes, the session leader gets SIGHUP.
    pid, master = pty.fork()
    if pid == 0:
        os.execve(disp, [disp, "watch"], env)
    drain(master, 2)
    os.close(master)

    def reap():
        done, status = os.waitpid(pid, os.WNOHANG)
        return os.waitstatus_to_exitcode(status) if done else None

    first = wait_exit(pid, reap)
    print(f"с SIGHUP:  {first}")

    # The terminal is not the controlling one: there will be no signal.
    master, slave = os.openpty()
    proc = subprocess.Popen(
        [disp, "watch"], stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True
    )
    drain(master, 2)
    os.close(master)
    os.close(slave)
    second = wait_exit(proc.pid, proc.poll)
    print(f"без SIGHUP: {second}")
    return 0 if first.startswith("ok") and second.startswith("ok") else 1


if __name__ == "__main__":
    sys.exit(main())
