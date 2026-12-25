#!/usr/bin/env python3
"""The TTY half of the launch contract (docs/CLI-LAUNCH-PLAN.md §5).

`cargo test` can only spawn processes with a pipe on stdin, which is the
*non*-terminal branch. The row that needs a real terminal is "bare `close` opens
the TUI", so this script allocates a pty and checks two things that must never
swap places:

  * bare `close`      -> enters the alternate screen (ESC[?1049h)  [TUI]
  * `close --help`    -> prints Usage on stdout, never enters it   [text]

Run:  python3 scripts/tests/test-launch-pty.py [path-to-close]
Exit: 0 when both hold, 1 otherwise.
"""
import os
import pty
import select
import subprocess
import sys
import tempfile
import time

ALT_SCREEN = b"\x1b[?1049h"


def run_in_pty(argv, seconds=2.0):
    """Run argv on a pty, collect output for a bounded time, then kill it."""
    master, slave = pty.openpty()
    env = dict(os.environ)
    # Keep the run out of the real app data: the TUI opens the session store.
    home = tempfile.mkdtemp(prefix="close-pty-home-")
    env["HOME"] = home
    env["CLOSE_CODE_DATA_DIR"] = os.path.join(home, "data")
    proc = subprocess.Popen(
        argv, stdin=slave, stdout=slave, stderr=slave, close_fds=True, env=env
    )
    os.close(slave)
    buf = b""
    deadline = time.time() + seconds
    try:
        while time.time() < deadline:
            ready, _, _ = select.select([master], [], [], 0.1)
            if not ready:
                continue
            try:
                chunk = os.read(master, 65536)
            except OSError:
                break
            if not chunk:
                break
            buf += chunk
            if proc.poll() is not None and ALT_SCREEN in buf:
                break
    finally:
        if proc.poll() is None:
            proc.kill()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
        os.close(master)
    return proc.returncode, buf


def check(name, ok, detail):
    print(f"{'ok  ' if ok else 'FAIL'}  {name}")
    if not ok:
        print(f"      {detail}")
    return ok


def main():
    cli = sys.argv[1] if len(sys.argv) > 1 else os.environ.get("CLOSE_CLI_PATH")
    if not cli or not os.path.exists(cli):
        print("usage: test-launch-pty.py <path-to-close binary>", file=sys.stderr)
        return 2

    code, out = run_in_pty([cli])
    ok_tui = check(
        "bare close enters the TUI on a terminal",
        ALT_SCREEN in out,
        f"no {ALT_SCREEN!r} in {len(out)} bytes; first bytes: {out[:80]!r}",
    )

    code, out = run_in_pty([cli, "--help"])
    ok_help = check(
        "close --help stays text even on a terminal",
        code == 0 and b"Usage" in out and ALT_SCREEN not in out,
        f"exit={code} alt_screen={ALT_SCREEN in out} first bytes: {out[:80]!r}",
    )

    return 0 if (ok_tui and ok_help) else 1


if __name__ == "__main__":
    sys.exit(main())
