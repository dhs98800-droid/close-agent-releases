#!/usr/bin/env python3
"""Does a draft survive a question card taking the keyboard?

Reported as a 1.1.19 review BLOCK: the composer cleared `input` on entry, so
a draft typed while a turn was running was silently dropped when an
`ask_user` card arrived - while the code comment claimed it was kept.

The probe drives the real binary in a pty (110x34), answers the terminal's
OSC 10/11 queries so the palette is the dark one, and uses a mock server that
streams two sentences and then stalls for three seconds, which is the window
the draft is typed in. It then answers the card with `1` and reads the screen.

    draft_after_card      the draft is visible again once the card is gone
    draft_was_the_buffer  pressing Enter sends that very draft

Both are true on a fixed build. To see them false, point it at `2adc4cf`
(1.1.19 before the fix): that one yielded the keyboard but cleared the
buffer on entry. On 1.1.18 (`28978d9`) they are also true, but for the wrong
reason - that build does not process events while you type, so the card never
appears (`card_mid_draft` is false) and the `1` lands in the draft instead:

    python3 scripts/v1119-draft-probe.py <path-to-close>
"""

import fcntl, json, os, pty, re, select, shutil, signal, struct, sys, termios, threading, time
from http.server import BaseHTTPRequestHandler, HTTPServer

PORT = 18891
# Absolute, because the child chdirs before exec: a relative path would be
# resolved against the scratch workspace and never found.
BIN = os.path.abspath(os.path.expanduser(sys.argv[1])) if len(sys.argv) > 1 else os.path.abspath(os.path.expanduser(
    "~/work/1.1.6/Close-Agent-Source-1.1.5/target/release/close"))
COLS, ROWS = 110, 34

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_POST(self):
        n = int(self.headers.get("content-length") or 0)
        body = json.loads(self.rfile.read(n) or b"{}")
        has_tool = any(m.get("role") == "tool" for m in body.get("messages", []))
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        def emit(c):
            self.wfile.write(b"data: " + json.dumps(c, ensure_ascii=False).encode() + b"\n\n")
            self.wfile.flush()

        if not has_tool:
            # stream a little first, then stall, so the user has a real window
            # to be mid-draft when the question card arrives
            for piece in ("Let me look at the backup first.", "Found two copies."):
                emit({"choices": [{"delta": {"content": piece}, "finish_reason": None}]})
            time.sleep(3.0)
            args = json.dumps({"question": "Which backup should be deleted?", "options": ["the older one", "both"]}, ensure_ascii=False)
            chunks = [
                {"choices": [{"delta": {"role": "assistant", "tool_calls": [
                    {"index": 0, "id": "c1", "type": "function",
                     "function": {"name": "ask_user", "arguments": ""}}]}, "finish_reason": None}]},
                {"choices": [{"delta": {"tool_calls": [
                    {"index": 0, "function": {"arguments": args}}]}, "finish_reason": None}]},
                {"choices": [{"delta": {}, "finish_reason": "tool_calls"}]},
            ]
        else:
            chunks = [{"choices": [{"delta": {"content": "Done as you asked.[DONE]"},
                                    "finish_reason": "stop"}]}]
        for c in chunks:
            emit(c)
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()

class Screen:
    def __init__(s, cols, rows):
        s.c, s.r = cols, rows
        s.g = [[" "] * cols for _ in range(rows)]
        s.x = s.y = 0
        s.buf = b""
    def feed(s, data):
        s.buf += data
        while s.buf:
            b = s.buf
            i = 0
            while i < len(b):
                ch = b[i]
                if ch == 0x1b:
                    if i + 1 < len(b) and b[i+1:i+2] == b"[":
                        m = re.match(rb"\x1b\[([0-9;?]*)([@-~])", b[i:])
                        if not m:
                            if len(b) - i < 16: break
                            i += 1; continue
                        params, final = m.group(1).decode(), m.group(2)
                        if final in b"Hf":
                            p = [int(x) for x in params.split(";") if x.isdigit()]
                            s.y = (p[0] - 1) if len(p) > 0 else 0
                            s.x = (p[1] - 1) if len(p) > 1 else 0
                            s.y = max(0, min(s.r-1, s.y)); s.x = max(0, min(s.c-1, s.x))
                        elif final == b"J":
                            s.g = [[" "] * s.c for _ in range(s.r)]
                        elif final == b"K":
                            for x in range(s.x, s.c): s.g[s.y][x] = " "
                        i += m.end(); continue
                    if i + 1 < len(b) and b[i+1:i+2] == b"]":
                        m = re.match(rb"\x1b\][^\x07\x1b]*(\x07|\x1b\\)", b[i:])
                        if not m:
                            if len(b) - i < 64: break
                            i += 1; continue
                        i += m.end(); continue
                    i += 2; continue
                if ch == 0x0d:
                    s.x = 0; i += 1; continue
                if ch == 0x0a:
                    s.y = min(s.r-1, s.y+1); i += 1; continue
                if ch < 0x20:
                    i += 1; continue
                # decode one utf-8 char
                for ln in (1, 2, 3, 4):
                    try:
                        c = b[i:i+ln].decode("utf-8")
                        if c:
                            break
                    except UnicodeDecodeError:
                        c = None
                if not c:
                    if len(b) - i < 4: break
                    i += 1; continue
                w = 2 if ord(c[0]) > 0x1100 and len(c) == 1 and _wide(c) else 1
                if s.x < s.c:
                    s.g[s.y][s.x] = c
                    if w == 2 and s.x + 1 < s.c: s.g[s.y][s.x+1] = ""
                s.x = min(s.c-1, s.x + w)
                i += ln
            s.buf = b[i:]
            if i == 0: break
    def text(s):
        return "\n".join("".join(x for x in row).rstrip() for row in s.g)

def _wide(c):
    o = ord(c)
    return (0x1100 <= o <= 0x115F or 0x2E80 <= o <= 0xA4CF or 0xAC00 <= o <= 0xD7A3
            or 0xF900 <= o <= 0xFAFF or 0xFE30 <= o <= 0xFE6F or 0xFF00 <= o <= 0xFF60
            or 0xFFE0 <= o <= 0xFFE6)

def main():
    srv = HTTPServer(("127.0.0.1", PORT), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()

    home = "/tmp/draftprobe/home"
    shutil.rmtree(home, ignore_errors=True)
    os.makedirs(home + "/.close-code", exist_ok=True)
    cfg = open(os.path.expanduser("~/.close-code/config.toml"), encoding="utf-8").read()
    cfg = re.sub(r'^base_url = ".*"$', f'base_url = "http://127.0.0.1:{PORT}/v1"', cfg, flags=re.M)
    cfg = re.sub(r'^sandbox = ".*"$', 'sandbox = "danger"', cfg, flags=re.M)
    open(home + "/.close-code/config.toml", "w", encoding="utf-8").write(cfg)

    ws = "/tmp/draftprobe/ws"; shutil.rmtree(ws, ignore_errors=True); os.makedirs(ws)
    env = dict(os.environ, HOME=home, CLOSE_CODE_HOME=home + "/.close-code",
               TERM="xterm-256color", COLORTERM="truecolor", COLUMNS=str(COLS), LINES=str(ROWS))
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(ws)
        os.execvpe(BIN, [BIN], env)

    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
    scr = Screen(COLS, ROWS)
    raw = bytearray()
    lock = threading.Lock()
    answered = {"n": 0}

    def reader():
        while True:
            try:
                r, _, _ = select.select([fd], [], [], 0.2)
            except OSError:
                return
            if fd in r:
                try:
                    d = os.read(fd, 65536)
                except OSError:
                    return
                if not d: return
                with lock:
                    raw.extend(d)
                scr.feed(d)
                if b"11;?" in d or b"10;?" in d:
                    for _ in range(2):
                        try:
                            os.write(fd, b"\x1b]10;rgb:cdcd/cdcd/cdcd\x07\x1b]11;rgb:1e1e/1e1e/1e1e\x07")
                        except OSError:
                            pass
    threading.Thread(target=reader, daemon=True).start()

    def wait_for(pred, secs, what):
        t0 = time.time()
        while time.time() - t0 < secs:
            if pred(scr.text()):
                return True
            time.sleep(0.05)
        return False

    def send(s):
        os.write(fd, s.encode())

    res = {}
    wait_for(lambda t: "Close Agent" in t, 20, "brand")
    time.sleep(0.6)
    send("i"); time.sleep(0.3)
    send("go"); time.sleep(0.2); send("\r")

    # back in Normal after a submit: press `i` again, then type the draft
    # while the turn runs, WITHOUT submitting.
    time.sleep(0.6)
    send("i"); time.sleep(0.3)
    send("draft-in-progress")
    res["draft_before_card"] = wait_for(lambda t: "draft-in-progress" in t, 3, "draft")
    res["card_mid_draft"] = wait_for(lambda t: "Question" in t, 25, "card")
    time.sleep(0.5)
    res["draft_visible_under_card"] = "draft-in-progress" in scr.text()

    send("1"); time.sleep(0.4); send("\r")
    time.sleep(1.2)
    t_after = scr.text()
    res["card_gone"] = "Question" not in t_after
    res["draft_after_card"] = "draft-in-progress" in t_after

    # the draft must actually be the live buffer: Enter sends it
    send("\r"); time.sleep(1.0)
    res["draft_was_the_buffer"] = "draft-in-progress" in scr.text()

    try:
        os.write(fd, b"\x11"); time.sleep(0.3)
        os.kill(pid, signal.SIGKILL)
    except OSError:
        pass
    srv.shutdown()
    for k, v in res.items():
        print(f"{k:28} {v}")
    print("---FINAL SCREEN---")
    print(scr.text())

main()
