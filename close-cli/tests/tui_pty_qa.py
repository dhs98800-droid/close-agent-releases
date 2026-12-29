#!/usr/bin/env python3
"""PTY acceptance checks for the 3.1.1 TUI fixes (F-G3-02 / F-G3-03 / F-G3-07)."""
import fcntl
import http.server
import json
import os
import pty
import re
import select
import shutil
import signal
import sqlite3
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time


def write_config(home, data, ws, port):
    for d in (home, data, ws):
        os.makedirs(d, exist_ok=True)
    lines = [
        "providers = []",
        "",
        "[kernel]",
        "max_tasks = 8",
        "mem_limit_mb = 512",
        "",
        "[runtime]",
        'log_level = "warn"',
        'cache_dir = "%s"' % os.path.join(data, "cache"),
        "workers = 4",
        "",
        "[plugins]",
        "builtin_paths = []",
        "user_paths = []",
        "auto_load = false",
        "",
        "[model]",
        'provider = "openai"',
        'base_url = "http://127.0.0.1:%d/v1"' % port,
        'api_key = "qa-key"',
        'model_name = "qa-stub"',
        "vision_enabled = false",
        'autonomy_level = "full"',
        "trust_mode = true",
        "",
        "[tools]",
        'allowed_dirs = ["%s"]' % ws,
        "",
    ]
    with open(os.path.join(home, "config.toml"), "w") as fh:
        fh.write("\n".join(lines))


class Stub:
    def __init__(self, mode, note_path):
        self.mode = mode
        self.note_path = note_path
        self.requests = []
        self.lock = threading.Lock()
        outer = self

        class H(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *a):
                pass

            def do_GET(self):
                body = json.dumps({"object": "list", "data": [{"id": "qa-stub", "object": "model"}]}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(n) if n else b"{}"
                try:
                    req = json.loads(raw.decode("utf-8"))
                except Exception:
                    req = {}
                with outer.lock:
                    outer.requests.append(req)
                    req_no = len(outer.requests)
                if not self.path.endswith("/chat/completions"):
                    body = b'{"error":"unknown path"}'
                    self.send_response(404)
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                if outer.mode == "slow":
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Cache-Control", "no-cache")
                    self.send_header("Connection", "keep-alive")
                    self.end_headers()
                    try:
                        for i in range(120):
                            piece = {"id": "c", "object": "chat.completion.chunk", "created": 1,
                                     "model": "qa-stub",
                                     "choices": [{"index": 0, "delta": {"content": "x"}, "finish_reason": None}]}
                            self.wfile.write(("data: " + json.dumps(piece) + "\n\n").encode())
                            self.wfile.flush()
                            time.sleep(0.1)
                    except Exception:
                        return
                    return
                # toolrow mode: first request asks for read_file, second answers.
                has_tool = any(m.get("role") == "tool" for m in (req.get("messages") or []))
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "keep-alive")
                self.end_headers()

                def chunk(payload, finish=None):
                    obj = {"id": "qa", "object": "chat.completion.chunk", "created": 1,
                           "model": "qa-stub",
                           "choices": [{"index": 0, "delta": payload, "finish_reason": finish}]}
                    self.wfile.write(("data: " + json.dumps(obj) + "\n\n").encode())
                    self.wfile.flush()

                if not has_tool:
                    chunk({"tool_calls": [{
                        "index": 0, "id": "call_qa_1", "type": "function",
                        "function": {"name": "read_file",
                                     "arguments": json.dumps({"path": outer.note_path})},
                    }]})
                    chunk({}, "tool_calls")
                else:
                    chunk({"role": "assistant", "content": "done reading [DONE]"})
                    chunk({}, "stop")
                self.wfile.write(b"data: [DONE]\n\n")
                self.wfile.flush()

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def stop(self):
        self.server.shutdown()


class TuiProc:
    def __init__(self, binary, home, data, cwd):
        self.master, self.slave = pty.openpty()
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
        env = dict(os.environ)
        env.update({
            "CLOSE_CODE_HOME": home,
            "CLOSE_CODE_DATA_DIR": data,
            "CLOSE_CODE_KEYRING": "memory",
            "TERM": "xterm-256color",
            "NO_COLOR": "1",
        })
        self.proc = subprocess.Popen(
            [binary], stdin=self.slave, stdout=self.slave, stderr=self.slave,
            env=env, cwd=cwd, start_new_session=True, close_fds=True,
        )
        os.set_blocking(self.master, False)
        self.buf = b""

    def pump(self, seconds=0.1):
        end = time.time() + seconds
        while time.time() < end:
            r, _, _ = select.select([self.master], [], [], 0.05)
            if r:
                try:
                    chunk = os.read(self.master, 65536)
                except OSError:
                    break
                if not chunk:
                    break
                self.buf += chunk

    def wait_for(self, needle, timeout=12.0):
        needle = needle.encode() if isinstance(needle, str) else needle
        end = time.time() + timeout
        while time.time() < end:
            self.pump(0.1)
            if needle in self.buf:
                return True
            if self.proc.poll() is not None:
                self.pump(0.1)
                return needle in self.buf
        return False

    def text(self):
        return self.buf.decode("utf-8", "replace")

    def plain(self):
        # ratatui repositions the cursor per cell, so raw bytes can split a
        # word with escape sequences: strip them before matching user text.
        s = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", self.text())
        s = re.sub(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)", "", s)
        return s

    def send(self, data):
        if isinstance(data, str):
            data = data.encode()
        os.write(self.master, data)
        time.sleep(0.05)

    def wait_exit(self, timeout=8.0):
        end = time.time() + timeout
        while time.time() < end:
            self.pump(0.1)
            if self.proc.poll() is not None:
                self.pump(0.2)
                return self.proc.returncode
        return None

    def close(self):
        if self.proc.poll() is None:
            try:
                os.kill(self.proc.pid, signal.SIGKILL)
            except Exception:
                pass
            try:
                self.proc.wait(timeout=3)
            except Exception:
                pass
        try:
            os.close(self.master)
        except Exception:
            pass
        try:
            os.close(self.slave)
        except Exception:
            pass


def scenario_ctrlc(binary):
    root = tempfile.mkdtemp(prefix="close-qa-ctrlc-")
    try:
        home, data, ws = [os.path.join(root, n) for n in ("home", "data", "ws")]
        note = os.path.join(ws, "note.txt")
        os.makedirs(ws, exist_ok=True)
        open(note, "w").write("hello\n")
        stub = Stub("slow", note)
        write_config(home, data, ws, stub.port)
        t = TuiProc(binary, home, data, ws)
        try:
            assert t.wait_for("qa-stub", 12), "TUI never became ready:\n" + t.text()[-2000:]
            t.send("i")
            t.send("hello slow\r")
            deadline = time.time() + 8
            while time.time() < deadline and not stub.requests:
                t.pump(0.1)
            assert stub.requests, "model was never called:\n" + t.text()[-2000:]
            # Wait until streaming is visibly running.
            t.wait_for("Streaming", 4) or t.wait_for("Thinking", 2)
            t.send("\x03")
            time.sleep(0.4)
            assert t.proc.poll() is None, "first Ctrl+C exited the app instead of cancelling:\n" + t.text()[-2000:]
            # The cooperative cancel must settle in the DB as an interrupted turn.
            db = os.path.join(data, "close.db")
            settled = False
            deadline = time.time() + 6
            while time.time() < deadline:
                t.pump(0.1)
                if t.proc.poll() is not None:
                    break
                if os.path.exists(db):
                    try:
                        con = sqlite3.connect(db)
                        rows = con.execute(
                            "SELECT role, content FROM messages ORDER BY id"
                        ).fetchall()
                        con.close()
                        if any(r[0] == "assistant" and "interrupted before the turn finished" in r[1]
                               for r in rows):
                            settled = True
                            break
                    except Exception:
                        pass
            assert t.proc.poll() is None, "app exited after cancel:\n" + t.text()[-2000:]
            assert settled, "the cancelled turn was not persisted:\n" + t.text()[-2000:]
            # v5.0.0: the status row is now English and ratatui repaints only the
            # cells that changed ("Streaming..." shares the S/t cells with
            # "Stopped"), so a diff stream never carries the whole word. A window
            # resize forces a full repaint of the same screen; then assert the
            # word is visibly on screen.
            fcntl.ioctl(t.master, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 101, 0, 0))
            t.pump(0.6)
            assert "Stopped" in t.plain(), "screen did not show Stopped:\n" + t.plain()[-2000:]
            t.send("\x03")
            code = t.wait_exit(6)
            assert code == 0, "second Ctrl+C did not exit cleanly: %r\n%s" % (code, t.text()[-2000:])
        finally:
            t.close()
            stub.stop()
    finally:
        shutil.rmtree(root, ignore_errors=True)
    print("OK ctrlc-cancel-stays-then-quits")


def scenario_toolrow(binary):
    root = tempfile.mkdtemp(prefix="close-qa-toolrow-")
    try:
        home, data, ws = [os.path.join(root, n) for n in ("home", "data", "ws")]
        note = os.path.join(ws, "note.txt")
        os.makedirs(ws, exist_ok=True)
        open(note, "w").write("tool row content\n")
        stub = Stub("toolrow", note)
        write_config(home, data, ws, stub.port)
        t = TuiProc(binary, home, data, ws)
        try:
            assert t.wait_for("qa-stub", 12), "TUI never became ready:\n" + t.text()[-2000:]
            t.send("i")
            t.send("read the note\r")
            db = os.path.join(data, "close.db")
            deadline = time.time() + 12
            roles = []
            ok = False
            while time.time() < deadline:
                t.pump(0.1)
                if os.path.exists(db):
                    try:
                        con = sqlite3.connect(db)
                        roles = [r[0] for r in con.execute(
                            "SELECT role FROM messages ORDER BY id"
                        ).fetchall()]
                        if "tool" in roles and "assistant" in roles:
                            ok = True
                            con.close()
                            break
                        con.close()
                    except Exception:
                        pass
            assert ok, "TUI tool row was not persisted; roles=%r screen:\n%s" % (roles, t.text()[-2000:])
            con = sqlite3.connect(db)
            rows = con.execute(
                "SELECT role, content, tool_calls FROM messages ORDER BY id"
            ).fetchall()
            con.close()
            tool_rows = [r for r in rows if r[0] == "tool"]
            assert tool_rows, "no tool row: %r" % (rows,)
            blob = " ".join(str(x) for x in tool_rows)
            assert "read_file" in blob and ('"status": "ok"' in blob or '"status":"ok"' in blob), \
                "tool row metadata missing: %r" % (tool_rows,)
            t.send("q")
            code = t.wait_exit(6)
            assert code == 0, "q did not exit cleanly: %r\n%s" % (code, t.text()[-2000:])
        finally:
            t.close()
            stub.stop()
    finally:
        shutil.rmtree(root, ignore_errors=True)
    print("OK toolrow-persisted", roles)


def scenario_sigterm(binary):
    root = tempfile.mkdtemp(prefix="close-qa-sigterm-")
    try:
        home, data, ws = [os.path.join(root, n) for n in ("home", "data", "ws")]
        os.makedirs(ws, exist_ok=True)
        write_config(home, data, ws, 9)
        t = TuiProc(binary, home, data, ws)
        try:
            assert t.wait_for("qa-stub", 12), "TUI never became ready:\n" + t.text()[-2000:]
            before = termios.tcgetattr(t.slave)
            assert not (before[3] & termios.ICANON), "child should be in raw mode (ICANON off)"
            os.kill(t.proc.pid, signal.SIGTERM)
            code = t.wait_exit(8)
            assert code == -signal.SIGTERM, "SIGTERM should still terminate with signal, got %r" % (code,)
            after = termios.tcgetattr(t.slave)
            assert after[3] & termios.ICANON and after[3] & termios.ECHO and after[3] & termios.ISIG, \
                "termios was not restored after SIGTERM: %r" % (after,)
            out = t.buf
            assert b"\x1b[?1049l" in out, "alternate screen was not left:\n%r" % out[-800:]
            assert b"\x1b[?2004l" in out, "bracketed paste was not disabled:\n%r" % out[-800:]
            assert b"\x1b[?25h" in out, "cursor was not shown:\n%r" % out[-800:]
        finally:
            t.close()
    finally:
        shutil.rmtree(root, ignore_errors=True)
    print("OK sigterm-restores-terminal")


def main():
    if len(sys.argv) < 3:
        print("usage: tui_pty_qa.py <ctrlc|toolrow|sigterm> <close-binary>")
        return 2
    scenario, binary = sys.argv[1], sys.argv[2]
    if scenario == "ctrlc":
        scenario_ctrlc(binary)
    elif scenario == "toolrow":
        scenario_toolrow(binary)
    elif scenario == "sigterm":
        scenario_sigterm(binary)
    else:
        print("unknown scenario", scenario)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
