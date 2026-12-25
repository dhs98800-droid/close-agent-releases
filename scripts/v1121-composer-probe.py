#!/usr/bin/env python3
"""Dump the terminal's composer, frame by frame, for the v1.1.21 report.

The point is to make "a line copied itself" falsifiable: this prints the screen
after each keystroke so two identical adjacent rows (or a row that keeps text
the previous frame had) show up as data instead of as a memory.

  python3 scripts/v1121-composer-probe.py <path-to-close> [--cols 100] [--rows 30]

Needs a terminal config pointing at a mock (see CHANGELOG-1.1.21 §5); nothing
here talks to a real provider.
"""
import argparse, fcntl, os, pty, select, struct, sys, termios, threading, time, unicodedata

def _wide(ch):
    return unicodedata.east_asian_width(ch) in ("W", "F")

class Screen:
    """Minimal VT: cursor addressing, erase-to-end-of-line, wide glyphs.

    The wide-glyph part is not cosmetic: counting a CJK character as one column
    walks the cursor left by one per glyph, so `ESC[K` erases from the wrong
    place and the next frame looks like it copied a line. That artefact is what
    the first version of this probe reported to the author.
    """
    def __init__(self, cols, rows):
        self.COLS, self.ROWS = cols, rows
        self.g = [[" "] * cols for _ in range(rows)]
        self.x = self.y = 0
    def put(self, ch):
        if ch == "\r": self.x = 0; return
        if ch == "\n":
            self.y = min(self.y + 1, self.ROWS - 1); return
        if ch < " ": return
        w = 2 if _wide(ch) else 1
        if self.x + w > self.COLS: self.x = self.COLS - w
        if 0 <= self.y < self.ROWS and 0 <= self.x < self.COLS:
            self.g[self.y][self.x] = ch
            if w == 2 and self.x + 1 < self.COLS: self.g[self.y][self.x + 1] = ""
        self.x += w
        if self.x >= self.COLS: self.x = self.COLS - 1
    def csi(self, params, final):
        p = [int(v) if v.isdigit() else 0 for v in params.split(";")] if params else []
        if final in "Hf":
            self.y = min(((p[0] if p else 1) or 1) - 1, self.ROWS - 1)
            self.x = min(((p[1] if len(p) > 1 else 1) or 1) - 1, self.COLS - 1)
        elif final == "J" and (p[0] if p else 0) == 2:
            self.g = [[" "] * self.COLS for _ in range(self.ROWS)]; self.x = self.y = 0
        elif final == "K":
            n = p[0] if p else 0
            if 0 <= self.y < self.ROWS:
                rng = range(self.x, self.COLS) if n == 0 else (range(0, self.x + 1) if n == 1 else range(self.COLS))
                for i in rng: self.g[self.y][i] = " "
    def apply(self, s):
        i = 0
        while i < len(s):
            c = s[i]
            if c == "\x1b" and i + 1 < len(s):
                if s[i+1] == "[":
                    j = i + 2
                    while j < len(s) and not ("@" <= s[j] <= "~"): j += 1
                    if j < len(s): self.csi(s[i+2:j], s[j])
                    i = j + 1; continue
                if s[i+1] == "]":
                    j = i + 2
                    while j < len(s) and s[j] not in ("\x07", "\x1b"): j += 1
                    i = j + 2; continue
                i += 2; continue
            self.put(c); i += 1
    def text(self):
        return "\n".join("".join(r).rstrip() for r in self.g)

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary")
    ap.add_argument("--cols", type=int, default=100)
    ap.add_argument("--rows", type=int, default=30)
    ap.add_argument("--line", type=int, default=150)
    ap.add_argument("--draft-lines", type=int, default=9)
    a = ap.parse_args()

    pid, fd = pty.fork()
    if pid == 0:
        os.execvpe(a.binary, [a.binary], dict(os.environ))
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", a.rows, a.cols, 0, 0))
    raw = bytearray()
    def reader():
        while True:
            try:
                r, _, _ = select.select([fd], [], [], 0.2)
                if r:
                    b = os.read(fd, 65536)
                    if not b: return
                    raw.extend(b)
            except OSError:
                return
    threading.Thread(target=reader, daemon=True).start()

    def screen():
        s = Screen(a.cols, a.rows); s.apply(raw.decode("utf-8", "replace")); return s.text()

    end = time.time() + 25
    while time.time() < end and "Close Agent" not in raw.decode("utf-8", "replace"):
        time.sleep(0.1)
    time.sleep(0.6)

    os.write(fd, b"i"); time.sleep(0.4)
    payload = "".join(chr(ord("a") + (i * 7 + i // 26) % 26) for i in range(a.line))
    for i in range(0, len(payload), 10):
        os.write(fd, payload[i:i+10].encode()); time.sleep(0.05)
    print("=== a long single line: the tail must be visible ===")
    for row in screen().splitlines():
        if row.startswith("›"): print(repr(row))
    os.write(fd, b"\x1b"); time.sleep(0.4)

    os.write(fd, b"i"); time.sleep(0.4)
    for k in range(a.draft_lines):
        os.write(fd, f"line{k}".encode())
        if k < a.draft_lines - 1: os.write(fd, b"\x1b\r")
        time.sleep(0.08)
    time.sleep(0.5)
    print(f"=== {a.draft_lines} draft lines: the caret line must be on screen ===")
    for row in screen().splitlines():
        if "line" in row: print(repr(row))
    os.write(fd, b"\x1b"); time.sleep(0.3)
    os.write(fd, b"q"); time.sleep(0.3)

if __name__ == "__main__":
    main()
