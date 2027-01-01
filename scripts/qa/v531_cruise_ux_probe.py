#!/usr/bin/env python3
"""v5.3.1 Cruise Mode UX probe: real close web + scripted model + real Chrome.

No external service and no real config are touched: every scenario runs in an
isolated CLOSE_CODE_HOME / CLOSE_CODE_DATA_DIR / workspace under --root, with a
loopback OpenAI-compatible endpoint that scripts the replies per model URL.

HTTP scenarios (real `close web` process):
  1. chain       relay round -> Continue round -> [DONE] -> on + completed;
  2. question    model hands control back -> paused awaiting_user, mode on;
  3. user stop   stop while cruising -> paused cancelled -> resume ->
                 completed (one-click recovery);
  4. guardrail   3 no-progress relay rounds -> paused no_progress, mode on;
  5. restart     a chain that was cruising when the server died comes back
                 paused/interrupted; a completed chain survives a restart.

Browser scenario (real headless Chrome over CDP, screenshots under --out;
pass --skip-browser in environments where the local Chrome process cannot reach
loopback and drive the same page in the app's built-in Browser instead):
  off -> click -> on -> send -> cruising (round + usage + Stop) -> Stop ->
  paused (reason + Resume + Turn off) -> Resume -> completed -> reload keeps
  the completed line; plus layout checks (alignment, no overlap) and a
  question-paused screenshot from the same UI flow.

Usage:
    python3 scripts/qa/v531_cruise_ux_probe.py --binary target/debug/close
"""
import argparse
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.join(REPO, "scripts"))

RESULTS = []


def check(name, cond, detail=""):
    RESULTS.append({"name": name, "ok": bool(cond), "detail": str(detail)[:400]})
    print(("PASS " if cond else "FAIL ") + name + ((" :: " + str(detail)[:300]) if detail and not cond else ""))
    return bool(cond)


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


class ScriptState(object):
    def __init__(self):
        self.lock = threading.Lock()
        self.continue_calls = {}
        self.requests = []


STATE = ScriptState()


def user_texts(body):
    out = []
    for m in body.get("messages") or []:
        if not isinstance(m, dict) or m.get("role") != "user":
            continue
        c = m.get("content")
        if isinstance(c, list):
            c = "".join((p.get("text") or "") for p in c if isinstance(p, dict))
        out.append(str(c or "").strip())
    return out


def last_user_text(body):
    texts = user_texts(body)
    return texts[-1] if texts else ""


def gate_key(body):
    joined = " ".join(user_texts(body))
    if "long build" in joined:
        return "crash"
    if "release report" in joined:
        return "ui"
    if "build the report" in joined:
        return "stop"
    return "gate"


class MockHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_args):
        pass

    def _reply_text(self, body, mode):
        last = last_user_text(body)
        if mode == "chain":
            # Empty reply = Unanswered relay; the Continue round closes [DONE].
            text = "all done\n[DONE]" if last == "Continue" else ""
        elif mode == "question":
            text = "Which option do you prefer?"
        elif mode == "relay":
            # Empty replies never show progress, so the stall guardrail pauses.
            text = ""
        elif mode == "gate":
            if last == "Continue":
                key = gate_key(body)
                with STATE.lock:
                    n = STATE.continue_calls.get(key, 0) + 1
                    STATE.continue_calls[key] = n
                if n == 1:
                    # The UI scenario keeps the round alive long enough for a
                    # person (or a browser probe) to read it and click Stop.
                    time.sleep(6.0 if key == "ui" else 2.5)
                text = "all done\n[DONE]"
            else:
                text = ""
        else:
            text = ""
        return text, last

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length)
        try:
            body = json.loads(raw)
        except Exception:
            body = {}
        parts = [p for p in self.path.split("/") if p]
        mode = parts[1] if len(parts) > 1 and parts[0] == "m" else "relay"
        text, last = self._reply_text(body, mode)
        with STATE.lock:
            STATE.requests.append({"mode": mode, "last_user": last[:80]})
        model = body.get("model", "scripted")
        usage = {"prompt_tokens": 120, "completion_tokens": 8, "total_tokens": 128}
        if body.get("stream"):
            base = {"id": "cmpl-probe", "object": "chat.completion.chunk", "created": 0, "model": model}
            chunk1 = {"choices": [{"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": None}]}
            chunk2 = {"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}], "usage": usage}
            data = (b"data: " + json.dumps(dict(base, **chunk1)).encode() + b"\n\n"
                    + b"data: " + json.dumps(dict(base, **chunk2)).encode() + b"\n\n"
                    + b"data: [DONE]\n\n")
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        payload = {
            "id": "cmpl-probe", "object": "chat.completion", "created": 0, "model": model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
            "usage": usage,
        }
        data = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class Scenario(object):
    def __init__(self, binary, root, mock_port, mode):
        self.binary = binary
        self.root = os.path.join(root, mode)
        self.home = os.path.join(self.root, "home")
        self.data = os.path.join(self.root, "data")
        self.work = os.path.join(self.root, "work")
        for d in (self.home, self.data, self.work):
            os.makedirs(d, exist_ok=True)
        self.env = dict(os.environ)
        self.env.update({
            "CLOSE_CODE_HOME": self.home,
            "CLOSE_CODE_DATA_DIR": self.data,
            "CLOSE_CODE_WORKSPACE": self.work,
            "CLOSE_CODE_KEYRING": "qa-memory",
            "CLOSE_NO_BROWSER": "1",
            "RUST_LOG": "warn",
        })
        self.mode = mode
        self.mock_port = mock_port
        self.proc = None
        self.lines = []
        self.port = None
        self.token = None
        self.log = None

    def add_model(self):
        args = [self.binary, "models", "add", "--name", "scripted",
                "--base-url", "http://127.0.0.1:%d/m/%s/v1" % (self.mock_port, self.mode),
                "--model", "scripted-model", "--wire", "openai",
                "--api-key", "local-probe-key", "--activate"]
        r = subprocess.run(args, env=self.env, cwd=self.work, capture_output=True, text=True, timeout=60)
        if r.returncode != 0:
            raise RuntimeError("models add failed: %s %s" % (r.stdout[-400:], r.stderr[-400:]))
        # The QA memory keyring forgets entries when the CLI exits, so put the
        # loopback-only placeholder key in plaintext in this isolated config.
        cfg_path = os.path.join(self.home, "config.toml")
        with open(cfg_path, "r") as fh:
            text = fh.read()
        text = re.sub(r'api_key = ""\napi_key_ref = "keyring:[^"]+"',
                      'api_key = "local-probe-key"', text)
        with open(cfg_path, "w") as fh:
            fh.write(text)

    def start(self, port=None):
        marker = os.path.join(self.root, "model.added")
        if not os.path.exists(marker):
            self.add_model()
            with open(marker, "w") as fh:
                fh.write("ok\n")
        self.port = port or free_port()
        self.log = open(os.path.join(self.data, "web.log"), "ab")
        self.proc = subprocess.Popen(
            [self.binary, "web", "--host", "127.0.0.1", "--port", str(self.port), "--no-open"],
            env=self.env, cwd=self.work, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, bufsize=1, start_new_session=True,
        )
        ready = threading.Event()
        pat = re.compile(r"(http://127\.0\.0\.1:(\d+)/#token=([^\s]+))")

        def pump():
            for line in self.proc.stdout:
                self.lines.append(line)
                self.log.write(line.encode())
                self.log.flush()
                m = pat.search(line)
                if m:
                    self.port = int(m.group(2))
                    self.token = m.group(3)
                    ready.set()
        threading.Thread(target=pump, daemon=True).start()
        if not ready.wait(timeout=45):
            raise RuntimeError("close web did not print its URL: %s" % "".join(self.lines[-10:]))
        time.sleep(0.4)
        return self

    def stop(self, hard=False):
        if self.proc and self.proc.poll() is None:
            try:
                os.killpg(os.getpgid(self.proc.pid), signal.SIGKILL if hard else signal.SIGTERM)
            except Exception:
                try:
                    self.proc.kill()
                except Exception:
                    pass
            try:
                self.proc.wait(timeout=8)
            except Exception:
                pass
        self.proc = None
        if self.log:
            try:
                self.log.close()
            except Exception:
                pass
            self.log = None

    def url(self):
        return "http://127.0.0.1:%d/#token=%s" % (self.port, self.token)

    def api(self, method, path, body=None, timeout=30):
        data = None
        headers = {"Authorization": "Bearer " + (self.token or "")}
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request("http://127.0.0.1:%d%s" % (self.port, path),
                                     data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                raw = resp.read().decode()
                return json.loads(raw) if raw else {}
        except urllib.error.HTTPError as e:
            raise RuntimeError("%s %s -> HTTP %s: %s" % (method, path, e.code, e.read().decode()[:400]))

    def new_session(self):
        d = self.api("POST", "/api/sessions", {})
        sid = d.get("task_id") or d.get("id") or d.get("session_id")
        if not sid:
            raise RuntimeError("session create returned %r" % (d,))
        self.api("POST", "/api/session/active", {"session_id": sid})
        return sid

    def cruise(self, sid):
        return self.api("GET", "/api/sessions/%s/cruise" % sid)

    def cruise_action(self, sid, action):
        return self.api("POST", "/api/sessions/%s/cruise" % sid, {"action": action})

    def chat(self, sid, text):
        return self.api("POST", "/api/chat", {"input": text, "session_id": sid, "mode": "do"})

    def wait_cruise(self, sid, pred, timeout=40.0):
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            last = self.cruise(sid)
            if pred(last):
                return last
            time.sleep(0.2)
        raise RuntimeError("cruise condition timed out, last=%r" % (last,))


def http_scenarios(binary, root, mock_port):
    # 1. chain to completion + restart persistence
    s = Scenario(binary, root, mock_port, "chain").start()
    try:
        sid = s.new_session()
        st = s.cruise(sid)
        check("chain: starts off", st.get("state") == "off" and st.get("enabled") is False, st)
        on = s.cruise_action(sid, "on")
        check("chain: POST action on -> on", on.get("state") == "on" and on.get("enabled") is True, on)
        s.chat(sid, "write the report")
        done = s.wait_cruise(sid, lambda c: (c.get("last_outcome") or {}).get("code") == "completed", 45)
        check("chain: completes with state on", done.get("state") == "on" and done.get("enabled") is True, done)
        check("chain: last_round is 1", done.get("last_round") == 1, done)
        check("chain: tokens accounted", int(done.get("tokens_used") or 0) > 0, done)
        reqs = [r for r in STATE.requests if r["mode"] == "chain"]
        check("chain: continuation prompt sent", any(r["last_user"] == "Continue" for r in reqs), reqs[-4:])
        port = s.port
        s.stop()
        # restart on the same port and data dir: completed chain stays readable
        s.start(port=port)
        back = s.cruise(sid)
        check("restart: completed chain persists (on + completed)",
              back.get("enabled") is True and back.get("state") == "on"
              and (back.get("last_outcome") or {}).get("code") == "completed", back)
    finally:
        s.stop()

    # 2. model question -> paused awaiting_user, Cruise still on
    s = Scenario(binary, root, mock_port, "question").start()
    try:
        sid = s.new_session()
        s.cruise_action(sid, "on")
        s.chat(sid, "plan the export")
        paused = s.wait_cruise(sid, lambda c: c.get("state") == "paused", 50)
        out = paused.get("last_outcome") or {}
        check("question: pauses awaiting_user, mode stays on",
              paused.get("enabled") is True and out.get("code") == "awaiting_user", paused)
        check("question: pause note explains the wait",
              "waiting for you" in str(out.get("message") or ""), out)
        reqs = [r for r in STATE.requests if r["mode"] == "question"]
        check("question: no Continue prompt was injected",
              all(r["last_user"] != "Continue" for r in reqs), reqs[-4:])
    finally:
        s.stop()

    # 3. user stop while cruising -> paused -> resume -> completed
    s = Scenario(binary, root, mock_port, "gate").start()
    try:
        sid = s.new_session()
        s.cruise_action(sid, "on")
        s.chat(sid, "build the report")
        cruising = s.wait_cruise(sid, lambda c: c.get("state") == "cruising", 30)
        check("stop: cruising before the stop", cruising.get("round") == 1 and cruising.get("enabled") is True, cruising)
        s.api("POST", "/api/sessions/%s/cancel" % sid, {})
        paused = s.wait_cruise(sid, lambda c: c.get("state") == "paused", 20)
        out = paused.get("last_outcome") or {}
        check("stop: pauses cancelled and keeps Cruise on",
              paused.get("enabled") is True and out.get("code") == "cancelled"
              and "stopped the turn" in str(out.get("message") or ""), paused)
        resumed = s.cruise_action(sid, "resume")
        check("resume: starts cruising round 1", resumed.get("state") == "cruising" and resumed.get("round") == 1, resumed)
        done = s.wait_cruise(sid, lambda c: (c.get("last_outcome") or {}).get("code") == "completed", 30)
        check("resume: resumed chain completes", done.get("state") == "on" and done.get("enabled") is True, done)
    finally:
        s.stop()

    # 4. guardrail: endless relay pauses no_progress, mode stays on
    s = Scenario(binary, root, mock_port, "relay").start()
    try:
        sid = s.new_session()
        s.cruise_action(sid, "on")
        s.chat(sid, "keep trying")
        paused = s.wait_cruise(sid, lambda c: c.get("state") == "paused", 60)
        out = paused.get("last_outcome") or {}
        check("guardrail: no_progress pause with reason",
              paused.get("enabled") is True and out.get("code") == "no_progress"
              and "no progress" in str(out.get("message") or ""), paused)
    finally:
        s.stop()

    # 5. crash while cruising -> restart -> paused interrupted (never loops)
    s = Scenario(binary, root, mock_port, "gate").start()
    try:
        sid = s.new_session()
        s.cruise_action(sid, "on")
        s.chat(sid, "long build")
        s.wait_cruise(sid, lambda c: c.get("state") == "cruising", 30)
        port = s.port
        s.stop(hard=True)
        time.sleep(0.3)
        s.start(port=port)
        back = s.cruise(sid)
        out = back.get("last_outcome") or {}
        check("crash restart: running chain recovered as paused/interrupted",
              back.get("enabled") is True and back.get("state") == "paused"
              and out.get("code") == "interrupted", back)
    finally:
        s.stop()


def measure_layout(page):
    return page.eval("""
(function(){
  var btn = document.getElementById('cruise-btn');
  var send = document.getElementById('send-btn');
  var note = document.getElementById('cruise-note');
  var inner = document.querySelector('.composer-inner');
  if (!btn || !send || !inner) return null;
  var b = btn.getBoundingClientRect(), s = send.getBoundingClientRect(), i = inner.getBoundingClientRect();
  var n = note ? note.getBoundingClientRect() : null;
  return {
    label: (btn.querySelector('.cruise-label') || {}).textContent || '',
    state: btn.getAttribute('data-state'),
    pressed: btn.getAttribute('aria-pressed'),
    btn: {l:b.left, r:b.right, t:b.top, b:b.bottom, w:b.width, h:b.height},
    send: {l:s.left, r:s.right, t:s.top, b:s.bottom, h:s.height},
    inner: {l:i.left, r:i.right, t:i.top, b:i.bottom},
    note: n ? {l:n.left, r:n.right, w:n.width, h:n.height, hidden: note.classList.contains('hidden')} : null,
    noteText: (note ? (note.querySelector('.cruise-note-text') ? note.querySelector('.cruise-note-text').textContent : note.textContent) : ''),
    vw: window.innerWidth,
    overflowX: document.documentElement.scrollWidth > window.innerWidth + 1
  };
})()
""")


def check_layout(page, tag, shotdir, expected_label=None):
    m = measure_layout(page)
    if not m:
        check("layout %s: composer present" % tag, False, m)
        return None
    btn, send, inner = m["btn"], m["send"], m["inner"]
    if expected_label is not None:
        check("layout %s: label is %r" % (tag, expected_label), m["label"] == expected_label, m["label"])
    check("layout %s: cruise button left of Send" % tag, btn["r"] <= send["l"] - 1,
          "btn.r=%.1f send.l=%.1f" % (btn["r"], send["l"]))
    check("layout %s: same height as Send" % tag, abs(btn["h"] - send["h"]) <= 1.5,
          "btn.h=%.1f send.h=%.1f" % (btn["h"], send["h"]))
    cy_btn = (btn["t"] + btn["b"]) / 2.0
    cy_send = (send["t"] + send["b"]) / 2.0
    check("layout %s: vertically centred with Send" % tag, abs(cy_btn - cy_send) <= 1.5,
          "btn.cy=%.1f send.cy=%.1f" % (cy_btn, cy_send))
    check("layout %s: button inside the composer" % tag,
          btn["l"] >= inner["l"] - 1 and btn["r"] <= inner["r"] + 1 and btn["t"] >= inner["t"] - 1 and btn["b"] <= inner["b"] + 1,
          "btn=%r inner=%r" % (btn, inner))
    check("layout %s: no horizontal overflow" % tag, not m["overflowX"], m["overflowX"])
    if m["note"] and not m["note"]["hidden"]:
        check("layout %s: status line within the viewport" % tag,
              m["note"]["l"] >= 0 and m["note"]["r"] <= m["vw"] + 1,
              "note=%r vw=%s" % (m["note"], m["vw"]))
    return m


def browser_scenarios(binary, root, mock_port, out):
    from cdp import Chrome
    shots = os.path.join(out, "screens")
    os.makedirs(shots, exist_ok=True)
    chrome = Chrome(os.path.join(root, "chrome"))
    chrome.start()
    try:
        # ---- gate scenario drives off/on/cruising/paused/resume/completed ----
        s = Scenario(binary, root, mock_port, "gate").start()
        try:
            sid = s.new_session()
            page = chrome.new_page(s.url(), width=1280, height=900)
            page.wait("typeof CruiseMode !== 'undefined' && !!document.getElementById('cruise-btn')", timeout=25)
            page.wait("!!document.getElementById('cruise-btn').getAttribute('data-state')", timeout=15)
            time.sleep(0.6)
            m = check_layout(page, "off", shots, "Cruise")
            check("ui off: aria-pressed false", m and m["pressed"] == "false", m)
            page.screenshot(os.path.join(shots, "01-off-1280.png"))

            # click the switch: off -> on (armed)
            page.click("#cruise-btn", settle=0.2)
            page.wait("document.getElementById('cruise-btn').getAttribute('data-state') === 'on'", timeout=10)
            time.sleep(0.4)
            m = check_layout(page, "on", shots, "Cruise on")
            check("ui on: aria-pressed true", m and m["pressed"] == "true", m)
            check("ui on: status line announces the mode",
                  "Cruise Mode on" in (m["noteText"] if m else ""), m and m["noteText"])
            page.screenshot(os.path.join(shots, "02-on-1280.png"))

            # send a task: cruising round 1 appears while the scripted model sleeps
            page.click("#task-input", settle=0.1)
            page.type_text("build the release report")
            page.click("#send-btn", settle=0.2)
            page.wait("document.getElementById('cruise-btn').getAttribute('data-state') === 'cruising'", timeout=30)
            time.sleep(0.4)
            m = check_layout(page, "cruising", shots, "Cruising")
            check("ui cruising: round + ceiling shown",
                  "round 1 of 200" in (m["noteText"] if m else ""), m and m["noteText"])
            check("ui cruising: Stop is one click away",
                  page.eval("!!document.getElementById('cruise-note-stop')"), None)
            page.screenshot(os.path.join(shots, "03-cruising-1280.png"))

            # one-click Stop in the status line -> paused (resumable)
            page.click("#cruise-note-stop", settle=0.2)
            page.wait("document.getElementById('cruise-btn').getAttribute('data-state') === 'paused'", timeout=15)
            time.sleep(0.4)
            m = check_layout(page, "paused", shots, "Cruise paused")
            check("ui paused: reason visible", "you stopped the turn" in (m["noteText"] if m else ""), m and m["noteText"])
            check("ui paused: Resume and Turn off are present",
                  page.eval("!!document.getElementById('cruise-note-resume') && !!document.getElementById('cruise-note-off')"), None)
            page.screenshot(os.path.join(shots, "04-paused-1280.png"))

            # Resume -> round 1 again -> scripted model closes with [DONE]
            page.click("#cruise-note-resume", settle=0.2)
            page.wait("document.getElementById('cruise-btn').getAttribute('data-state') === 'on' && "
                      "(document.getElementById('cruise-note').textContent || '').indexOf('Task finished') !== -1", timeout=30)
            time.sleep(0.4)
            m = check_layout(page, "completed", shots, "Cruise on")
            check("ui completed: never shows Cruising",
                  m and m["state"] == "on" and "Task finished" in m["noteText"], m)
            page.screenshot(os.path.join(shots, "05-completed-1280.png"))

            # reload: state restored from GET, not from memory
            page.goto(s.url(), settle=0.8)
            page.wait("document.getElementById('cruise-btn').getAttribute('data-state') === 'on'", timeout=20)
            page.wait("(document.getElementById('cruise-note').textContent || '').indexOf('Task finished') !== -1", timeout=10)
            m = check_layout(page, "reloaded", shots, "Cruise on")
            check("ui reload: completed line restored", m and "Task finished" in m["noteText"], m and m["noteText"])
            page.screenshot(os.path.join(shots, "06-reloaded-1280.png"))

            # narrow viewport: the same controls stay on one line
            page.arm(width=760, height=900)
            time.sleep(0.5)
            m2 = check_layout(page, "narrow-760", shots, "Cruise on")
            check("ui narrow: switch label still readable", m2 and m2["btn"]["w"] >= 80, m2 and m2["btn"])
            page.screenshot(os.path.join(shots, "07-narrow-760.png"))
            page.arm(width=1280, height=900)
            page.close()
        finally:
            s.stop()

        # ---- question scenario: model hands control back -> paused waiting ----
        s = Scenario(binary, root, mock_port, "question").start()
        try:
            sid = s.new_session()
            page = chrome.new_page(s.url(), width=1280, height=900)
            page.wait("typeof CruiseMode !== 'undefined' && !!document.getElementById('cruise-btn')", timeout=25)
            page.wait("!!document.getElementById('cruise-btn').getAttribute('data-state')", timeout=15)
            time.sleep(0.5)
            page.click("#cruise-btn", settle=0.2)
            page.wait("document.getElementById('cruise-btn').getAttribute('data-state') === 'on'", timeout=10)
            page.click("#task-input", settle=0.1)
            page.type_text("plan the export")
            page.click("#send-btn", settle=0.2)
            page.wait("document.getElementById('cruise-btn').getAttribute('data-state') === 'paused'", timeout=50)
            time.sleep(0.4)
            m = check_layout(page, "question-paused", shots, "Cruise paused")
            check("ui question: waiting-for-user reason shown",
                  "waiting for you" in (m["noteText"] if m else ""), m and m["noteText"])
            check("ui question: never shows Cruising while paused",
                  m and m["state"] == "paused", m and m["state"])
            page.screenshot(os.path.join(shots, "08-question-paused-1280.png"))
            page.close()
        finally:
            s.stop()
    finally:
        chrome.stop()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=os.path.join(REPO, "target", "debug", "close"))
    ap.add_argument("--root", default=None)
    ap.add_argument("--out", default=None)
    ap.add_argument("--skip-browser", action="store_true")
    args = ap.parse_args()

    root = args.root or tempfile.mkdtemp(prefix="close-v531-cruise-ux-")
    out = args.out or os.path.join(root, "proof")
    os.makedirs(out, exist_ok=True)
    binary = os.path.abspath(args.binary)
    if not os.path.exists(binary):
        print("missing binary: %s" % binary)
        return 2

    mock_port = free_port()
    server = ThreadingHTTPServer(("127.0.0.1", mock_port), MockHandler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    print("mock on %d, root %s" % (mock_port, root))
    try:
        http_scenarios(binary, root, mock_port)
        if not args.skip_browser:
            browser_scenarios(binary, root, mock_port, out)
    finally:
        server.shutdown()
    passed = sum(1 for r in RESULTS if r["ok"])
    failed = [r for r in RESULTS if not r["ok"]]
    summary = {"passed": passed, "failed": len(failed), "out": out, "results": RESULTS}
    with open(os.path.join(out, "result.json"), "w") as fh:
        json.dump(summary, fh, indent=2)
    print("\n%d passed, %d failed; proof in %s" % (passed, len(failed), out))
    return 0 if not failed else 1


if __name__ == "__main__":
    sys.exit(main())
