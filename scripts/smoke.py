#!/usr/bin/env python3
"""R12-D: the real app, in a real browser, eight scripts, eight screenshots.

The R11 QA ran the shipped JavaScript under a DOM shim. A user then installed
the build and found three things the shim could not see:

  * closing every tab never brought the six cards back (the cards were never
    painted at all: render() cleared #ws-body, and #ws-empty lives inside it),
  * nothing animated (same cause, plus a CSS rule that switched the panel's
    transitions off for the whole of every open),
  * it felt slow.

A shim has no nesting, no layout, no cascade and no frames. So every scenario
here drives the REAL binary over HTTP with a REAL Chrome over the DevTools
protocol, asserts against the REAL DOM, and leaves a PNG behind as the receipt.

    python3 scripts/smoke.py                    # all eight + perf, screenshots
    python3 scripts/smoke.py --only 3           # one scenario
    python3 scripts/smoke.py --keep             # leave the app and the data dir
    python3 scripts/smoke.py --no-perf          # skip the timing section

Artifacts: docs/v3/smoke/<NN-name>.png and docs/v3/smoke/report.json.

Nothing in here needs pip, node or chromedriver: scripts/cdp.py speaks the
DevTools protocol with the standard library, and the model is a local stub that
speaks the OpenAI wire format the app already uses.
"""

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "scripts"))

from cdp import Chrome  # noqa: E402

APP = os.path.join(ROOT, "target", "debug", "close-gui")
OUT = os.path.join(ROOT, "docs", "v3", "smoke")

# --------------------------------------------------------------------------
# the model: an OpenAI-compatible stub, so a turn is a REAL turn
# --------------------------------------------------------------------------
#
# Scenarios 6 and 8 need a model that calls a tool and a model that gets cut
# off. Both are behaviours of the wire, not of the UI, so the stub answers in
# the OpenAI chunk format the app parses:
#
#   user text contains TOOL   -> two tool calls, then a final answer
#   user text contains TRUNC  -> finish_reason "length" (a truncated turn)
#   anything else             -> one short answer
#
# It records every request so the scenario can prove what the app sent
# (max_tokens, whether the tool result came back).


class StubState(object):
    def __init__(self):
        self.requests = []
        self.lock = threading.Lock()
        # A budget that is too small stays too small: once a turn is truncated,
        # the next requests of that turn are truncated too. Without this the
        # follow-up "keep going" prompt got a full answer and the turn looked
        # like it had completed normally.
        self.truncate_next = 0
        self.bulk_issued = 0


class StubHandler(BaseHTTPRequestHandler):
    state = None  # set by start_stub

    def log_message(self, fmt, *args):  # keep the console for the receipts
        pass

    def _json(self, obj, code=200):
        body = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if "slow" in self.path:
            # A page that takes its time, so a tool row is observably RUNNING.
            time.sleep(float(self.path.split("slow=")[-1] or 1.5))
            body = b"<html><body>slow page</body></html>"
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if self.path.endswith("/models"):
            return self._json({"object": "list", "data": [{"id": "qa-stub", "object": "model"}]})
        return self._json({"ok": True})

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b"{}"
        try:
            req = json.loads(raw.decode("utf-8"))
        except ValueError:
            req = {}
        with StubHandler.state.lock:
            StubHandler.state.requests.append(
                {
                    "path": self.path,
                    "model": req.get("model"),
                    "max_tokens": req.get("max_tokens"),
                    "tools": len(req.get("tools") or []),
                    "messages": len(req.get("messages") or []),
                    "tool_results": len([m for m in (req.get("messages") or [])
                                         if m.get("role") == "tool"]),
                    "last_user": last_user_text(req),
                    "at": time.time(),
                }
            )
        if not self.path.endswith("/chat/completions"):
            return self._json({"error": "unknown path"}, 404)
        if not req.get("stream"):
            return self._json(non_stream_answer(req))
        return self.stream(req)

    # -- streaming ------------------------------------------------------
    def stream(self, req):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "keep-alive")
        self.end_headers()

        def chunk(delta, finish=None):
            payload = {
                "id": "chatcmpl-qa",
                "object": "chat.completion.chunk",
                "created": int(time.time()),
                "model": req.get("model") or "qa-stub",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            self.wfile.write(("data: " + json.dumps(payload) + "\n\n").encode("utf-8"))
            self.wfile.flush()

        text = last_user_text(req)
        small_budget = bool(req.get("max_tokens")) and int(req.get("max_tokens")) <= 64
        with StubHandler.state.lock:
            if small_budget or "TRUNC" in text.upper():
                StubHandler.state.truncate_next = 8
            truncated = small_budget or "TRUNC" in text.upper() or StubHandler.state.truncate_next > 0
            if StubHandler.state.truncate_next > 0:
                StubHandler.state.truncate_next -= 1
        saw_tool_result = any(m.get("role") == "tool" for m in (req.get("messages") or []))

        if truncated:
            chunk({"role": "assistant", "content": "This answer was written half-way"})
            chunk({"content": "and then cut off by the budget"})
            chunk({}, "length")
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
            return

        bulk = "BULK" in text.upper()
        wants_tools = ("TOOL" in text.upper() or "REVIEW" in text.upper()
                       or "APPROVE" in text.upper() or "STRICT" in text.upper())
        # BULK keeps asking for more calls until thirty have been issued; the
        # other prompts ask once and then answer.
        more = (StubHandler.state.bulk_issued < 30) if bulk else (not saw_tool_result)
        if wants_tools and more:
            calls = tool_plan(text)
            if calls:
                for i, call in enumerate(calls):
                    chunk({"tool_calls": [{
                        "index": i,
                        # Distinct ids: the frontend keys one card per call_id,
                        # and a repeated id would collapse rows into one.
                        "id": "call_qa_%d_%d" % (int(time.time() * 1000) % 1000000, i),
                        "type": "function",
                        "function": {"name": call["name"],
                                     "arguments": json.dumps(call["arguments"])},
                    }]})
                chunk({}, "tool_calls")
                self.wfile.write(b"data: [DONE]\n\n")
                self.wfile.flush()
                return


        workspace = StubHandler.state.workspace
        # The turn's own terminator. R11 made "[DONE]" the only thing that lets
        # a turn settle; without it the loop asks for more and ends on the
        # no-progress guard instead of finishing (the marker is stripped from
        # what the user sees).
        answer = "QA turn finished: %s.\n[DONE]" % workspace_summary(workspace)
        for piece in [answer]:
            chunk({"role": "assistant", "content": piece})
        chunk({}, "stop")
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


def last_user_text(req):
    for msg in reversed(req.get("messages") or []):
        if msg.get("role") == "user":
            content = msg.get("content")
            if isinstance(content, list):
                return " ".join(str(p.get("text", "")) for p in content if isinstance(p, dict))
            return str(content or "")
    return ""


def tool_plan(text):
    """The calls the stub makes for a prompt. REVIEW writes two files, BULK asks
    for thirty rows (the insertion measurement)."""
    ws = StubHandler.state.workspace
    if "R24" in text.upper():
        # R24: the LIVE row has to be photographed with one of each shape in
        # the same turn - a command, a file read, an edit whose diff the call
        # itself carries, a call that FAILS (so the failure marker has
        # something to sit on) and one call that is STILL RUNNING when the
        # probe takes its picture. Thirty rows in all, so that one screen is
        # really full and the rows-per-screen number is a measurement.
        start = StubHandler.state.bulk_issued
        if start >= 30:
            return []
        port = StubHandler.state.stub_port

        def writes(first, count):
            return [
                {"name": "write_file",
                 "arguments": {"path": os.path.join(ws, "qa-r24-bulk-%02d.txt" % i),
                               "content": "row %d" % i}}
                for i in range(first, first + count)
            ]

        if start == 0:
            StubHandler.state.bulk_issued = 10
            patch = ["*** Begin Patch", "*** Add File: qa-r24-patched.txt"]
            for i in range(17):
                patch.append("+r24 line %02d" % i)
            patch.append("*** End Patch")
            return [
                {"name": "run_shell",
                 "arguments": {"command": "echo r24-live-row"}},
                {"name": "read_file",
                 "arguments": {"path": os.path.join(ws, "qa-read.txt")}},
                # The patch carries its own +N/-M, so the row's counts are
                # numbers the call really made.
                {"name": "apply_patch",
                 "arguments": {"patch": "\n".join(patch)}},
                # A file that is not there: the call fails, and the row says so
                # on its own line instead of in a second block.
                {"name": "read_file",
                 "arguments": {"path": os.path.join(ws, "qa-missing-file.txt")}},
            ] + writes(0, 6)
        if start < 20:
            StubHandler.state.bulk_issued = start + 10
            return writes(start, 10)
        # The LAST round carries the call that is still running when the
        # picture is taken: the probe photographs a turn ON SCREEN, with the
        # rows above it already finished and said what they did.
        StubHandler.state.bulk_issued = 30
        return writes(20, 9) + [
            {"name": "fetch_page",
             "arguments": {"url": "http://127.0.0.1:%d/slow=8" % port}}
        ]
    if "BULK" in text.upper():
        # Thirty DISTINCT calls, ten per round: identical (tool, args) pairs are
        # what the duplicate guard exists to stop, and one wire message with
        # thirty calls is a shape a real model does not produce.
        start = StubHandler.state.bulk_issued
        if start >= 30:
            return []
        batch = min(10, 30 - start)
        StubHandler.state.bulk_issued = start + batch
        return [
            {"name": "write_file",
             "arguments": {"path": os.path.join(ws, "qa-bulk-%02d.txt" % i),
                           "content": "row %d\n" % i}}
            for i in range(start, start + batch)
        ]
    if "STRICT" in text.upper():
        # v3.0 R13-A: a page fetch the policy must refuse. It never leaves the
        # machine: [net] mode is switched to strict for this scenario, and
        # example.com is not on the allow list.
        return [{"name": "fetch_page", "arguments": {"url": "https://example.com/page"}}]
    if "APPROVE" in text.upper():
        # A high-risk call: run_shell is asked about even at full autonomy, so
        # the turn parks a real approval card in the transcript and raises the
        # sticky bar — the two things scenario 9 measures for overlap.
        # `rm -rf` is on the deterministic high-risk table (batch deletion), which
        # is what parks a call. `echo` would have been a LOW-risk command and the
        # turn would have run it without ever asking — silently producing no card
        # and a test that measures nothing. The directory does not exist.
        return [{"name": "run_shell",
                 "arguments": {"command": "rm -rf ./qa-approval-placeholder"}}]
    if "REVIEW" in text.upper():
        return [
            {"name": "write_file", "arguments": {"path": os.path.join(ws, "qa-created.txt"),
                                                "content": "alpha\nbeta\ngamma\n"}},
            {"name": "write_file", "arguments": {"path": os.path.join(ws, "qa-edited.txt"),
                                                "content": "one\nthree\n"}},
        ]
    # Two auto-approved calls, one of them a page that takes its time, so the
    # rows are observably RUNNING (and on screen) for about a second instead of
    # appearing as a finished summary. The running state is recorded by a
    # MutationObserver in the page, not by polling: a fast call can leave it
    # within a frame.
    port = StubHandler.state.stub_port
    return [
        {"name": "fetch_page",
         "arguments": {"url": "http://127.0.0.1:%s/slow=1.2" % port}},
        {"name": "read_file", "arguments": {"path": os.path.join(ws, "qa-read.txt")}},
    ]


def non_stream_answer(req):
    return {
        "id": "chatcmpl-qa",
        "object": "chat.completion",
        "created": int(time.time()),
        "model": req.get("model") or "qa-stub",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "QA stub answer."},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 12, "completion_tokens": 4, "total_tokens": 16},
    }


def workspace_summary(workspace):
    names = sorted(os.listdir(workspace)) if os.path.isdir(workspace) else []
    return "The workspace has " + ", ".join(names[:4]) if names else "The workspace is empty"


def start_stub(workspace):
    state = StubState()
    state.workspace = workspace
    state.stub_port = None  # filled in below, for the slow page URL
    StubHandler.state = state
    server = ThreadingHTTPServer(("127.0.0.1", 0), StubHandler)
    state.stub_port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, state


# --------------------------------------------------------------------------
# the app under test
# --------------------------------------------------------------------------


def free_port():
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


class App(object):
    def __init__(self, binary, home, data, workspace, stub_port, token, max_tokens=None):
        self.binary = binary
        self.home = home
        self.data = data
        self.workspace = workspace
        self.stub_port = stub_port
        self.token = token
        self.port = free_port()
        self.proc = None
        self.log = None
        self.max_tokens = max_tokens

    def write_config(self):
        for directory in (self.home, self.data, self.workspace):
            if not os.path.isdir(directory):
                os.makedirs(directory)
        # kernel, runtime, plugins and providers have no serde default, so a
        # config without them is rejected outright and the app silently runs on
        # its built-in defaults. (The repo's own config.example.toml is missing
        # all four — that is why this list is explicit.)
        lines = [
            "providers = []",
            "",
            "[kernel]",
            "max_tasks = 8",
            "mem_limit_mb = 512",
            "",
            "[runtime]",
            'log_level = "warn"',
            'cache_dir = "%s"' % os.path.join(self.data, "cache"),
            "workers = 4",
            "",
            "[plugins]",
            "builtin_paths = []",
            "user_paths = []",
            "auto_load = false",
            "",
            "[model]",
            'provider = "openai"',
            'base_url = "http://127.0.0.1:%d/v1"' % self.stub_port,
            'api_key = "qa-key"',
            'model_name = "qa-stub"',
            "vision_enabled = false",
            'autonomy_level = "full"',
            "trust_mode = true",
            "",
        ]
        if self.max_tokens:
            lines += ["max_tokens = %d" % self.max_tokens, ""]
        lines += [
            "[tools]",
            'allowed_dirs = ["%s"]' % self.workspace,
            "",
        ]
        with open(os.path.join(self.home, "config.toml"), "w") as fh:
            fh.write("\n".join(lines))

    def start(self):
        self.write_config()
        env = dict(os.environ)
        env.update({
            "CLOSE_CODE_HOME": self.home,
            "CLOSE_CODE_DATA_DIR": self.data,
            "CLOSE_CODE_WORKSPACE": self.workspace,
            "CLOSE_GUI_PORT": str(self.port),
            "CLOSE_API_TOKEN": self.token,
            "CLOSE_NO_BROWSER": "1",
            # v3.0 R13-B: a QA run must not touch (or prompt) the login keychain.
            # The in-process store exercises the same migration and the same
            # resolve path; only the backend changes.
            "CLOSE_CODE_KEYRING": "memory",
            "RUST_LOG": "warn",
        })
        self.log = open(os.path.join(self.data, "app.log"), "wb")
        self.proc = subprocess.Popen([self.binary], env=env, cwd=self.workspace,
                                     stdout=self.log, stderr=subprocess.STDOUT,
                                     start_new_session=True)
        deadline = time.time() + 45
        while time.time() < deadline:
            try:
                urllib.request.urlopen("http://127.0.0.1:%d/" % self.port, timeout=1).read()
                return self
            except Exception:
                if self.proc.poll() is not None:
                    raise RuntimeError("the app exited: see %s/app.log" % self.data)
                time.sleep(0.2)
        raise RuntimeError("the app never answered on %d" % self.port)

    def url(self):
        return "http://127.0.0.1:%d/#token=%s" % (self.port, self.token)

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except Exception:
                self.proc.kill()


# --------------------------------------------------------------------------
# a scenario is: a name, some actions, some assertions, one screenshot
# --------------------------------------------------------------------------


class Smoke(object):
    def __init__(self, page, out_dir):
        self.page = page
        self.out = out_dir
        self.results = []
        # A scenario that opens its own app (the truncation one runs a second
        # binary) screenshots THAT page, not the one the others share — and it
        # has to do it before it closes the page, so it can hand the path back.
        self.shot_page = None
        self.pre_shot = None

    def write(self, path, body):
        with open(path, "w") as fh:
            fh.write(body)

    def shot(self, name):
        path = os.path.join(self.out, name + ".png")
        (self.shot_page or self.page).screenshot(path)
        return path

    def check(self, ok, message, detail=None):
        if not ok:
            extra = "" if detail is None else "\n    " + json.dumps(detail, ensure_ascii=False)
            raise AssertionError(message + extra)

    def run(self, number, name, fn, shot_name=None):
        started = time.time()
        self.shot_page = None
        self.pre_shot = None
        entry = {"n": number, "name": name, "ok": False, "ms": 0, "notes": [], "shot": None}
        try:
            # A headless Chrome leaves this page HIDDEN once scenario 8's second
            # tab is closed, and a hidden page gets no animation frames at all
            # (measured: 25 rAF in 400ms visible, 1 hidden). A motion sample on a
            # hidden page reads a still image, and mouse input to it can stall.
            # The user is looking at the app; put it in front for each scenario.
            try:
                self.page.call("Page.bringToFront")
            except Exception:
                pass
            notes = fn() or []
            entry["notes"] = notes
            entry["ok"] = True
            if self.pre_shot:
                entry["shot"] = self.pre_shot
            elif shot_name:
                entry["shot"] = os.path.relpath(self.shot("%02d-%s" % (number, shot_name)), ROOT)
        except AssertionError as err:
            entry["error"] = str(err)
            try:
                entry["shot"] = os.path.relpath(self.shot("%02d-%s-failed" % (number, name)), ROOT)
            except Exception:
                pass
        except Exception as err:  # a harness failure is a red too
            entry["error"] = "%s: %s" % (type(err).__name__, err)
            try:
                entry["shot"] = os.path.relpath(self.shot("%02d-%s-error" % (number, name)), ROOT)
            except Exception:
                pass
        entry["ms"] = int((time.time() - started) * 1000)
        self.results.append(entry)
        mark = "OK  " if entry["ok"] else "RED "
        print("%s %d. %s (%dms)" % (mark, number, name, entry["ms"]))
        if not entry["ok"]:
            print("     " + entry["error"].replace("\n", "\n     "))
        return entry


# --------------------------------------------------------------------------
# page helpers: the vocabulary the scenarios are written in
# --------------------------------------------------------------------------

JS = {
    "openPanel": "(function(){var b=document.getElementById('workspace-btn');"
                 "if(b){b.click(); return true;} return false;})()",
    "panelOpen": "document.getElementById('workspace') && "
                 "!document.getElementById('workspace').classList.contains('hidden')",
    "cards": "document.querySelectorAll('#ws-empty .ws-entry').length",
    "tabs": "document.querySelectorAll('#ws-tabs .ws-tab').length",
    "tabKinds": "Array.prototype.map.call(document.querySelectorAll('#ws-tabs .ws-tab'),"
                "function(t){return t.getAttribute('data-kind');}).join(',')",
    "menu": "document.querySelectorAll('#ws-menu .ws-addmenu').length",
    "views": "document.querySelectorAll('#ws-body .ws-view').length",
    "emptyAttached": "(function(){var e=document.getElementById('ws-empty');"
                     "return !!(e && e.parentElement && e.parentElement.id==='ws-body');})()",
    "cardBox": "(function(){var c=document.querySelector('#ws-empty .ws-entry');"
               "if(!c) return null;var r=c.getBoundingClientRect();"
               "return {w:Math.round(r.width),h:Math.round(r.height),"
               "x:Math.round(r.left),y:Math.round(r.top)};})()",
}

# index.html ships one .ws-view per pane (browser, preview, files, agents,
# terminal, canvas, sidechat). The bug deleted all of them; the count is read
# here so the assertion cannot rot silently.
PANEL_VIEWS = 7

CARD = "document.querySelector('#ws-empty .ws-entry[data-kind=\"%s\"]')"
TAB_X = "document.querySelectorAll('#ws-tabs .ws-tab-x')[%d]"
MENU_ENTRY = "document.querySelector('#ws-menu .ws-entry[data-kind=\"%s\"]')"

# Allowing a parked call once is a real user step, and it is also what makes a
# row observably RUNNING for a whole second.
#
# v3.0 R13: this used to HAVE to click the sticky bar, because the card's own
# "Allow once" sat underneath it (measured: elementFromPoint over the card button
# returned .approval-float-title). The card's button is reachable again, and it
# is the one the scenario clicks — so every scenario that approves also proves
# the overlap is gone.
APPROVE_BTN = (
    "(function(){var c=document.querySelector('.approval-card .approval-btn.approve');"
    "if(c) return c;var f=document.querySelector('.approval-float .approval-btn.approve');"
    "if(f) return f;var bs=document.querySelectorAll('.approval-card button');"
    "for(var i=0;i<bs.length;i++){var t=bs[i].textContent||'';"
    "if(t.indexOf('Allow')>=0||t.toLowerCase().indexOf('allow')>=0) return bs[i];}"
    "return null;})()"
)


def sel(selector):
    """A CSS selector as the JS expression the click/drag helpers take."""
    return "document.querySelector(%s)" % json.dumps(selector)


def click_card(page, kind, settle=0.35):
    page.click(CARD % kind, settle=settle)


def open_menu(page, settle=0.25):
    page.click("document.querySelector('#ws-tabs .ws-tab-add')", settle=settle)


def menu_entry(page, kind, settle=0.45):
    page.click(MENU_ENTRY % kind, settle=settle)


def transition(page, selector):
    return page.eval(
        "(function(){var el=document.querySelector(%s); if(!el) return null;"
        "var cs=getComputedStyle(el);"
        "return {duration: cs.transitionDuration, property: cs.transitionProperty,"
        "animDuration: cs.animationDuration, animName: cs.animationName,"
        "animDelay: cs.animationDelay};})()" % json.dumps(selector)
    )


def wait_js(page, expression, timeout=20.0):
    return page.wait(expression, timeout=timeout)


def enter(page):
    for kind in ("keyDown", "keyUp"):
        page.call("Input.dispatchKeyEvent", type=kind, key="Enter", code="Enter",
                  windowsVirtualKeyCode=13, nativeVirtualKeyCode=13)
    time.sleep(0.05)


def send_task(page, text):
    """Type into the composer and press Send, like a user.

    Enter alone does NOT send in this app (Ctrl+Enter does, and the composer
    says so); clicking the button is the path every user takes.
    """
    page.click(sel("#task-input"), settle=0.1)
    page.eval("(function(){var i=document.getElementById('task-input');"
              "i.value='';i.focus();})()")
    page.type_text(text)
    typed = page.eval("document.getElementById('task-input').value")
    if typed.strip() != text.strip():
        raise RuntimeError("the composer holds %r, not %r" % (typed, text))
    page.click(sel("#send-btn"), settle=0.2)


def tab_count(page):
    return page.eval(JS["tabs"])


def approve_once(page):
    """Click the sticky approval bar's "Allow once", once, and confirm it took.

    The bar slides in; a click while it is still moving lands on nothing, so
    wait for a real box, click, and re-check the card instead of assuming.
    """
    visible = (
        "(function(){var b=%s;if(!b)return false;var r=b.getBoundingClientRect();"
        "return r.width>4&&r.height>4;})()" % APPROVE_BTN
    )
    page.wait(visible, timeout=25)
    for _ in range(3):
        page.click(APPROVE_BTN, settle=0.3)
        decided = page.eval(
            "(function(){var c=document.querySelector('.approval-card');if(!c) return true;"
            "return /approved|denied|failed|invalid/.test(c.className);})()"
        )
        if decided:
            return True
        time.sleep(0.4)
    return False


def open_workbench(page, settle=0.7):
    """Make sure the workbench is up. Every scenario states its own preconditions:
    a run with --only must not depend on the one before it."""
    if not page.eval(JS["panelOpen"]):
        page.eval(JS["openPanel"])
        page.wait(JS["panelOpen"], timeout=5)
    time.sleep(settle)


def fresh_conversation(page):
    """A new chat, so a scenario never reads the previous one's transcript.

    The session id matters for more than tidiness: Review asks
    /api/deliverables?session=<id>, and the id only exists once a conversation
    has been created by the client.
    """
    page.eval("(function(){try{newSession();return 1}catch(e){return 0}})()")
    page.wait("typeof currentSessionId === 'string' && currentSessionId.length > 0", timeout=10)
    time.sleep(0.6)


def reset_to_empty(page):
    """The state scenario 1 starts from: panel open, no tabs, six cards."""
    open_workbench(page)
    guard = 0
    while tab_count(page) > 0 and guard < 14:
        page.click("document.querySelector('#ws-tabs .ws-tab-x')", settle=0.25)
        guard += 1
    time.sleep(0.5)


def ensure_tabs(page, kinds):
    """Open one tab of each kind in order, through the + menu."""
    for kind in kinds:
        if tab_count(page) == 0:
            click_card(page, kind)
            continue
        open_menu(page)
        menu_entry(page, kind)


# --------------------------------------------------------------------------
# the eight scripts
# --------------------------------------------------------------------------


def scenario_1_empty(smoke):
    page = smoke.page
    reset_to_empty(page)
    time.sleep(0.9)  # let the spring settle and the cards finish arriving
    smoke.check(page.eval(JS["cards"]) == 6,
                "an empty workbench must show six cards, saw %s" % page.eval(JS["cards"]))
    smoke.check(page.eval(JS["emptyAttached"]),
                "#ws-empty is detached from #ws-body: the cards are painted into a node "
                "that is not in the document")
    boxes = page.eval(
        "Array.prototype.map.call(document.querySelectorAll('#ws-empty .ws-entry'),"
        "function(c){var r=c.getBoundingClientRect();"
        "return {k:c.getAttribute('data-kind'),w:Math.round(r.width),h:Math.round(r.height),"
        "inPanel: c.closest('#workspace')!==null, hit: (function(){"
        "var p=document.elementFromPoint(r.left+r.width/2,r.top+r.height/2);"
        "return !!(p && c.contains(p));})()};})"
    )
    smoke.check(len(boxes) == 6, "six cards expected, saw %d" % len(boxes))
    for box in boxes:
        smoke.check(box["w"] > 40 and box["h"] > 20,
                    "card %s has no size: %s" % (box["k"], box))
        smoke.check(box["hit"], "card %s is not hittable (something covers it)" % box["k"])
    smoke.check(page.eval(JS["views"]) == PANEL_VIEWS,
                "the %d panel views must still exist, saw %s"
                % (PANEL_VIEWS, page.eval(JS["views"])))
    return ["cards=%d" % len(boxes), "views=%d" % PANEL_VIEWS, "every card hittable"]


def scenario_2_add_tabs(smoke):
    page = smoke.page
    reset_to_empty(page)
    click_card(page, "browser")
    time.sleep(0.4)
    smoke.check(tab_count(page) == 1, "clicking a card opens one tab, saw %s" % tab_count(page))
    smoke.check(tab_count(page) == 1 and page.eval(JS["cards"]) == 0,
                "the cards go away with the first tab")
    open_menu(page)
    smoke.check(page.eval(JS["menu"]) == 1,
                "the + opens a menu in #ws-menu, saw %s" % page.eval(JS["menu"]))
    menu_box = page.box("document.querySelector('#ws-menu .ws-addmenu')")
    smoke.check(menu_box is not None, "the menu has no box (not laid out)")
    smoke.check(menu_box and menu_box["h"] > 40,
                "the menu is collapsed: %s" % (menu_box,))
    hit = page.eval(
        "(function(){var m=document.querySelector('#ws-menu .ws-addmenu');"
        "var b=m.getBoundingClientRect();"
        "var p=document.elementFromPoint(b.left+b.width/2,b.top+b.height/2);"
        "return !!(p && m.contains(p));})()"
    )
    smoke.check(hit, "the menu is painted over by something else (elementFromPoint missed it)")
    menu_entry(page, "files")
    time.sleep(0.4)
    smoke.check(tab_count(page) == 2, "choosing an entry opens the second tab, saw %s" % tab_count(page))
    smoke.check(page.eval(JS["menu"]) == 0, "the menu must be gone after a choice")
    smoke.check(page.eval(JS["tabKinds"]) == "browser,files",
                "tabs are %s" % page.eval(JS["tabKinds"]))
    return ["tabs=2", "menu opened in #ws-menu and closed on choice"]


def scenario_3_close_all(smoke):
    page = smoke.page
    reset_to_empty(page)
    click_card(page, "browser")
    time.sleep(0.3)
    open_menu(page)
    menu_entry(page, "files")
    time.sleep(0.4)
    smoke.check(tab_count(page) == 2, "two tabs are the starting point, saw %s" % tab_count(page))
    guard = 0
    while tab_count(page) > 0 and guard < 10:
        page.click("document.querySelector('#ws-tabs .ws-tab-x')", settle=0.3)
        guard += 1
    time.sleep(0.5)
    tabs = tab_count(page)
    cards = page.eval(JS["cards"])
    attached = page.eval(JS["emptyAttached"])
    smoke.check(tabs == 0, "tabs left: %d" % tabs)
    smoke.check(cards == 6,
                "closing the last tab must return the six cards, saw %d%s"
                % (cards, "" if attached else " (and #ws-empty is DETACHED from #ws-body)"))
    smoke.check(attached, "#ws-empty is not a child of #ws-body: the cards are invisible")
    smoke.check(page.eval(JS["views"]) == PANEL_VIEWS,
                "the %d panel views were destroyed: %s left"
                % (PANEL_VIEWS, page.eval(JS["views"])))
    box = page.eval(JS["cardBox"])
    smoke.check(box and box["w"] > 40, "the cards have no layout box: %s" % (box,))
    return ["tabs=0", "cards=6", "#ws-empty inside #ws-body",
            "views=%d" % PANEL_VIEWS]


def scenario_4_panel_motion(smoke):
    page = smoke.page
    open_workbench(page)
    durations = transition(page, ".ws-inner")
    smoke.check(durations is not None, ".ws-inner is missing")
    first = durations["duration"].split(",")[0].strip()
    seconds = float(first.replace("s", "")) if first.endswith("s") else 0.0
    smoke.check(seconds > 0.0,
                "the panel's own transition is disabled (%s)" % durations["duration"])
    smoke.check(abs(seconds - 0.14) < 0.002,
                "the panel transition must be 140ms, measured %s" % durations["duration"])
    # Sample the content layer across the close, frame by frame.
    page.eval(
        "(function(){window.__m=[];var el=document.querySelector('.ws-inner');"
        "var t0=performance.now();(function f(){"
        "if(!el) return;var cs=getComputedStyle(el);"
        "window.__m.push([Math.round(performance.now()-t0),cs.opacity,cs.transform]);"
        "if(window.__m.length<40) requestAnimationFrame(f);})();})()"
    )
    page.click(sel("#ws-close"), settle=0.0)
    time.sleep(0.9)
    samples = page.eval("window.__m")
    opacities = sorted({s[1] for s in samples})
    transforms = {s[2] for s in samples}
    smoke.check(len(opacities) >= 3,
                "the content did not fade during the close, opacities seen: %s" % opacities)
    smoke.check(len(transforms) >= 2, "the content did not move during the close")
    closed = page.eval("document.getElementById('workspace').classList.contains('hidden')")
    smoke.check(closed, "the panel is still visible after closing")
    # Re-open for the remaining scripts.
    page.eval(JS["openPanel"])
    wait_js(page, JS["panelOpen"], timeout=5)
    time.sleep(0.6)
    return ["transitionDuration=%s" % durations["duration"],
            "opacities through the close=%s" % opacities[:4],
            "transforms=%d distinct" % len(transforms)]


def scenario_5_narrow(smoke):
    page = smoke.page
    reset_to_empty(page)
    # Eight tabs: the six kinds once, then two more, so the strip has to give
    # way rather than fit.
    ensure_tabs(page, ["browser", "files", "terminal", "agents", "canvas", "sidechat",
                       "browser", "files"])
    time.sleep(0.4)
    smoke.check(tab_count(page) == 8, "expected 8 tabs, saw %d" % tab_count(page))
    view = page.eval("({w: window.innerWidth, h: window.innerHeight})")
    page.drag(sel("#ws-grip"), view["w"] - 320)
    time.sleep(0.6)
    panel = page.eval(
        "(function(){var p=document.getElementById('workspace');var r=p.getBoundingClientRect();"
        "return {w: Math.round(r.width), right: Math.round(r.right)};})()"
    )
    smoke.check(300 <= panel["w"] <= 340, "the panel did not land near 320px: %s" % (panel,))
    state = page.eval(
        "(function(){var strip=document.querySelector('.ws-tabstrip');"
        "var add=document.querySelector('.ws-tab-add');"
        "var titles=Array.prototype.map.call(document.querySelectorAll('#ws-tabs .ws-tab-title'),"
        "function(t){return Math.round(t.getBoundingClientRect().width);});"
        "var panel=document.getElementById('workspace').getBoundingClientRect();"
        "var sr=strip.getBoundingClientRect();"
        "var cs=getComputedStyle(strip);"
        # A tab scrolled out of the strip is CLIPPED by it, not painted outside
        # the panel. What must not happen is chrome painting past the panel edge:
        # the strip, the +, the badge and the close button.
        "var over=[];"
        "[['strip',sr],['add',add?add.getBoundingClientRect():null],"
        "['badge',document.getElementById('ws-badge').getBoundingClientRect()],"
        "['close',document.getElementById('ws-close').getBoundingClientRect()]]"
        ".forEach(function(pair){var r=pair[1];if(!r) return;"
        "if(r.right > panel.right+1 || r.left < panel.left-1) over.push(pair[0]);});"
        "var ar=add?add.getBoundingClientRect():null;"
        "var firstTab=document.querySelector('#ws-tabs .ws-tab');"
        "strip.scrollLeft=0;var firstLeft=firstTab?firstTab.getBoundingClientRect().left:0;"
        "strip.scrollLeft=strip.scrollWidth;var lastTab=strip.lastElementChild"
        "&&strip.lastElementChild.previousElementSibling;"
        "var lastRight=lastTab?lastTab.getBoundingClientRect().right:0;"
        "strip.scrollLeft=0;"
        "return {titles:titles, scrollable: strip.scrollWidth>strip.clientWidth+1,"
        "scrollWidth: strip.scrollWidth, clientWidth: strip.clientWidth,"
        "addVisible: !!ar && ar.width>8 && ar.right<=panel.right+1, over: over,"
        "clip: cs.overflowX, scrolledIntoView: lastRight>0,"
        "hitAdd: (function(){if(!ar) return false;var p=document.elementFromPoint("
        "ar.left+ar.width/2, ar.top+ar.height/2); return !!(p && add.contains(p));})()};})()"
    )
    smoke.check(max(state["titles"]) <= 8,
                "the tab names must collapse to icons, widths: %s" % state["titles"])
    smoke.check(state["scrollable"],
                "the strip must scroll horizontally (scrollWidth %s vs client %s)"
                % (state["scrollWidth"], state["clientWidth"]))
    smoke.check(state["addVisible"], "the + is out of the panel at 320px")
    smoke.check(state["hitAdd"], "the + is covered at 320px")
    smoke.check(not state["over"], "chrome overflows the panel: %s" % (state["over"],))
    smoke.check(state["clip"] in ("auto", "scroll"),
                "the strip must clip and scroll its tabs, overflow-x=%s" % state["clip"])
    smoke.check(state["scrolledIntoView"],
                "the last tab never came into view when the strip was scrolled to its end")
    return ["panel=%dpx" % panel["w"], "title widths=%s" % (state["titles"],),
            "strip scrollable", "+ visible and hittable", "no tab out of bounds"]


def watch_tool_rows(page):
    """Record inserted rows, removed rows, and the shine seen WHILE running.

    Reading the shine inside the observer is the only way to catch it: the
    computed ::after animation of a row that is running for 4 ms is still
    readable in the microtask after the attribute changed.
    """
    page.eval(
        "(function(){window.__rows=[];window.__rowRemoved=0;window.__shine=[];"
        "var t0=performance.now();var host=document.getElementById('dialogue');"
        "function noteShine(card){"
        "var line=card.querySelector('.tool-line');if(!line) return;"
        "var cs=getComputedStyle(line,'::after');"
        "window.__shine.push({t:Math.round(performance.now()-t0),"
        "tool:card.getAttribute('data-tool'),name:cs.animationName,dur:cs.animationDuration,"
        "status:card.getAttribute('data-status')});}"
        "var mo=new MutationObserver(function(list){list.forEach(function(m){"
        "if(m.type==='attributes' && m.target.classList && m.target.classList.contains('tool-card')){"
        "if(m.target.getAttribute('data-status')==='running') noteShine(m.target);}"
        "Array.prototype.forEach.call(m.addedNodes,function(n){"
        "if(n.nodeType===1 && n.classList && n.classList.contains('tool-card')){"
        "if(n.__qaSeq === undefined) n.__qaSeq = window.__rows.length;"
        "window.__rows.push({t:Math.round(performance.now()-t0),"
        "name:n.getAttribute('data-tool'),status:n.getAttribute('data-status')});"
        "if(n.getAttribute('data-status')==='running') noteShine(n);}});"
        "Array.prototype.forEach.call(m.removedNodes,function(n){"
        "if(n.nodeType===1 && n.classList && n.classList.contains('tool-card'))"
        "window.__rowRemoved+=1;});});});"
        "mo.observe(host,{childList:true,subtree:true,attributes:true,"
        "attributeFilter:['data-status']});window.__mo=mo;})()"
    )


def scenario_6_tool_rows(smoke):
    page = smoke.page
    open_workbench(page)
    fresh_conversation(page)
    before = page.eval("document.querySelectorAll('.tool-card').length")
    watch_tool_rows(page)
    send_task(page, "TOOL please look at the workspace file")
    wait_js(page, "document.querySelectorAll('.tool-card').length >= %d" % (before + 1),
            timeout=60)
    # Photograph it while the rows are still the OPEN group: once the answer
    # starts the group folds into one summary line.
    smoke.pre_shot = os.path.relpath(smoke.shot("06-tool-rows"), ROOT)
    wait_js(page, "document.querySelectorAll('.tool-card').length >= %d" % (before + 2),
            timeout=60)
    wait_js(page, "document.querySelectorAll('.tool-card[data-status=\"running\"]').length === 0",
            timeout=60)
    time.sleep(0.6)
    rows = page.eval("window.__rows")
    shine = page.eval("window.__shine") or []
    order = [r["t"] for r in rows]
    smoke.check(len(rows) >= 2, "expected two rows, saw %d" % (len(rows),))
    smoke.check(order == sorted(order), "the rows did not arrive in order: %s" % (order,))
    smoke.check(order[-1] > order[0],
                "the rows were inserted as one batch — a tool row must appear when its "
                "call starts, not when the turn is over: %s" % (order,))
    smoke.check(bool(shine),
                "no row was ever in the running state: the start event never reached the "
                "page before the call finished")
    names = {s["name"] for s in shine}
    smoke.check(names == {"row-shine"},
                "a running row must carry the shine, saw animationName=%s" % (names,))
    after = page.eval(
        "(function(){var cards=document.querySelectorAll('.tool-card');var moving=[];"
        "Array.prototype.forEach.call(cards,function(c){var line=c.querySelector('.tool-line');"
        "if(!line) return;var cs=getComputedStyle(line,'::after');"
        "if(cs.animationName !== 'none') moving.push(c.getAttribute('data-tool'));});"
        "return {moving: moving, statuses: Array.prototype.map.call(cards,function(c){"
        "return c.getAttribute('data-status');})};})()"
    )
    smoke.check(not after["moving"],
                "a finished row kept its shine: %s" % (after["moving"],))
    # Grouping MOVES a card into a .tool-group-body, which is a legitimate
    # removeChild; a re-render would instead build NEW nodes. So the check is
    # identity: every card on screen is one the observer saw appear.
    identity = page.eval(
        "(function(){var cards=document.querySelectorAll('.tool-card');var fresh=[];"
        "Array.prototype.forEach.call(cards,function(c){"
        "if(c.__qaSeq === undefined) fresh.push(c.getAttribute('data-tool'));});"
        "return {cards: cards.length, fresh: fresh, moved: window.__rowRemoved};})()"
    )
    smoke.check(not identity["fresh"],
                "rows were rebuilt instead of updated in place: %s" % (identity["fresh"],))
    return ["rows=%d, arrival offsets %s" % (len(rows), order),
            "running rows seen with the shine: %s" % ([(s["tool"], s["dur"]) for s in shine],),
            "after the turn: statuses=%s, no shine" % (after["statuses"],),
            "every row kept its identity (%s node moves while grouping)"
            % (page.eval("window.__rowRemoved"),)]


def scenario_7_review(smoke, ctx):
    page = smoke.page
    open_workbench(page)
    fresh_conversation(page)
    before = page.eval("document.querySelectorAll('.tool-card').length")
    send_task(page, "REVIEW please change two files")
    wait_js(page, "document.querySelectorAll('.tool-card').length >= %d" % (before + 2),
            timeout=60)
    wait_js(page, "document.querySelectorAll('.tool-card[data-status=\"running\"]').length === 0",
            timeout=60)
    time.sleep(1.2)
    # Open Terminal - Review and its Review half.
    if tab_count(page) == 0:
        click_card(page, "terminal")
    else:
        open_menu(page)
        menu_entry(page, "terminal")
    time.sleep(0.5)
    page.click(sel('.ws-seg-btn[data-subview="review"]'), settle=0.6)
    wait_js(page, "document.querySelectorAll('.review-row').length >= 2", timeout=20)
    # The numbers on a row are computed when the row is opened — "a count nobody
    # measured is not shown" — so open both, like a reader would.
    # Opening a row REPAINTS the list, so the node list is stale after the
    # first click: re-query by path each round.
    page.eval(
        "(async function(){"
        "var paths=Array.prototype.map.call(document.querySelectorAll('.review-row'),"
        "function(r){return r.getAttribute('data-path');});"
        "for(var i=0;i<paths.length;i++){"
        "var row=Array.prototype.filter.call(document.querySelectorAll('.review-row'),"
        "function(r){return r.getAttribute('data-path')===paths[i];})[0];"
        "if(!row) continue;row.click();"
        "await new Promise(function(r){setTimeout(r,450);});}"
        "return paths.length;})()"
    )
    wait_js(page, "Array.prototype.every.call(document.querySelectorAll('.review-stat'),"
                  "function(s){return s.textContent.indexOf('?') === -1;})", timeout=15)
    data = page.eval(
        "(function(){var rows=document.querySelectorAll('.review-file');"
        "return Array.prototype.map.call(rows,function(f){"
        "var name=f.querySelector('.review-name');var stat=f.querySelector('.review-stat');"
        "return {name: name?name.textContent.trim():'', stat: stat?stat.textContent.trim():''};});})()"
    )
    smoke.check(len(data) == 2, "the review panel must list two files, saw %d (%s)"
                % (len(data), data))
    stats = " ".join(row["stat"] for row in data)
    smoke.check("+3" in stats, "the created file must report +3 lines, stats: %s" % stats)
    smoke.check("-1" in stats, "the edited file must report -1 line, stats: %s" % stats)
    colours = page.eval(
        "(function(){var add=document.querySelectorAll('.review-stat .diff-add-n,"
        ".diff-add-n').length;var del=document.querySelectorAll('.diff-del-n').length;"
        "var cs=document.querySelector('.diff-add-n');var ds=document.querySelector('.diff-del-n');"
        "return {add:add, del:del, addColour: cs?getComputedStyle(cs).color:null,"
        "delColour: ds?getComputedStyle(ds).color:null};})()"
    )
    smoke.check(colours["add"] >= 1 and colours["del"] >= 1,
                "the diff head must show one green and one red number: %s" % (colours,))
    greens = page.eval(
        "Array.prototype.filter.call(document.querySelectorAll('.review-stat .add,"
        ".review-stat [data-add]'),function(n){return n.textContent.indexOf('+')===0;}).length"
    )
    return ["files=%s" % [row["name"] for row in data],
            "stats=%s" % stats,
            "add spans=%s" % greens]


def scenario_8_truncation(smoke, ctx):
    """A second app with a tiny max_tokens: the turn must end in 'waiting'."""
    app = App(ctx["app_binary"], ctx["home"] + "-trunc", ctx["data"] + "-trunc",
              ctx["workspace"], ctx["stub_port"], "qa-token-trunc", max_tokens=32)
    page = None
    try:
        app.start()
        page = ctx["chrome"].new_page(app.url(), width=1440, height=900)
        time.sleep(2.0)
        send_task(page, "TRUNC write me something long")
        wait_js(page, "document.querySelectorAll('.msg, .bubble, .assistant').length >= 1",
                timeout=40)
        time.sleep(2.5)
        texts = page.eval("document.getElementById('dialogue').innerText || ''")
        smoke.check("Reply cut off by the length limit" in texts,
                    "the truncated turn must say the reply was cut off by the length limit; transcript was:\n"
                    + texts[:600])
        state = page.eval(
            "(function(){var el=document.querySelector('[data-outcome], .turn-outcome');"
            "return el?{label:el.getAttribute('data-outcome')||el.className,"
            "text:el.innerText.slice(0,120)}:null;})()"
        )
        # Take the picture while this page is alive: run() would otherwise try
        # to shoot it after the finally below has closed it.
        smoke.shot_page = page
        smoke.pre_shot = os.path.relpath(smoke.shot("08-truncation"), ROOT)
        stub_saw = [r for r in ctx["stub"].requests if r["last_user"].upper().find("TRUNC") >= 0]
        smoke.check(bool(stub_saw), "the stub never saw the TRUNC turn")
        smoke.check(any((r["max_tokens"] or 0) <= 64 for r in stub_saw),
                    "the app did not send the small max_tokens: %s"
                    % [r["max_tokens"] for r in stub_saw])
        return ["line present", "max_tokens seen by the stub=%s"
                % [r["max_tokens"] for r in stub_saw], "outcome=%s" % (state,)]
    finally:
        if page is not None:
            try:
                page.close()
            except Exception:
                pass
        app.stop()


# --------------------------------------------------------------------------
# the five motions, in numbers
# --------------------------------------------------------------------------


def collect_motion(smoke):
    page = smoke.page
    if tab_count(page) > 0:
        guard = 0
        while tab_count(page) > 0 and guard < 12:
            page.click("document.querySelector('#ws-tabs .ws-tab-x')", settle=0.25)
            guard += 1
        time.sleep(0.5)
    measured = page.eval(
        "(function(){function dur(sel, pseudo){var el=document.querySelector(sel);"
        "if(!el) return null;var cs=getComputedStyle(el, pseudo||null);"
        "return {d: cs.transitionDuration, p: cs.transitionProperty,"
        "ad: cs.animationDuration, an: cs.animationName, del: cs.animationDelay};}"
        "var out={};out.panel=dur('.ws-inner');out.tab=dur('.ws-view');"
        "out.cards=dur('#ws-empty .ws-entry');"
        "var row=document.createElement('div');row.className='tool-card row-in';"
        "row.setAttribute('data-status','ok');var line=document.createElement('div');"
        "line.className='tool-line';row.appendChild(line);"
        "var host=document.createElement('div');host.style.position='fixed';"
        "host.style.left='-9999px';host.appendChild(row);document.body.appendChild(host);"
        "out.row=dur('.tool-card.row-in');"
        "var grp=document.createElement('div');grp.className='tool-group-body';"
        "host.appendChild(grp);out.group=dur('.tool-group-body');host.remove();"
        "return out;})()"
    )
    expect = {
        "panel": ("transition", 0.14),
        "tab": ("transition", 0.12),
        "row": ("animation", 0.08),
        "group": ("transition", 0.12),
        "cards": ("animation", 0.18),
    }
    lines = []
    for key, (kind, want) in expect.items():
        item = measured.get(key)
        smoke.check(item is not None, "%s has no computed style" % key)
        raw = item["d"] if kind == "transition" else item["ad"]
        first = (raw or "0s").split(",")[0].strip()
        value = float(first.replace("s", "")) if first.endswith("ms") is False else float(first.replace("ms", "")) / 1000.0
        smoke.check(abs(value - want) < 0.005,
                    "%s must be %dms, measured %s" % (key, int(want * 1000), raw))
        lines.append("%s=%s" % (key, raw))
    return lines


# --------------------------------------------------------------------------
# C: the four numbers
# --------------------------------------------------------------------------


def perf_tab_switch(page):
    samples = page.eval(
        "(function(){var snap=window.CloseWorkspace.tabs().tabs.slice();var out=[];"
        "for(var i=0;i<20;i++){var want=snap[(i*3)%snap.length];"
        "var btns=document.querySelectorAll('#ws-tabs .ws-tab');var hit=null;"
        "for(var k=0;k<btns.length;k++){if(btns[k].getAttribute('data-id')===want.id){hit=btns[k];break;}}"
        "if(!hit) continue;var t0=performance.now();hit.click();"
        "document.getElementById('ws-body').offsetHeight;"
        "out.push(Math.round((performance.now()-t0)*100)/100);}"
        "return out;})()"
    )
    return samples


def perf_tool_rows(page, smoke=None):
    page = page
    fresh_conversation(page)
    # A send only becomes a turn if the composer is idle: while a turn runs the
    # same button STOPS it, and a click would cancel instead of send.
    page.wait(
        "(function(){var b=document.getElementById('send-btn');"
        "return !!b && (b.textContent||'').indexOf('Stop') === -1;})()",
        timeout=15,
    )
    before = page.eval("document.querySelectorAll('.tool-card').length")
    watch_tool_rows(page)
    started = time.time()
    send_task(page, "TOOL BULK please run thirty checks")
    page.wait("document.getElementById('dialogue').innerText.indexOf('BULK') !== -1",
              timeout=15)
    try:
        wait_js(page, "document.querySelectorAll('.tool-card').length >= %d" % (before + 30),
                timeout=120)
    except RuntimeError:
        state = page.eval(
            "(function(){return {cards: document.querySelectorAll('.tool-card').length,"
            "session: String(currentSessionId), tail:"
            "document.getElementById('dialogue').innerText.slice(-240)};})()"
        )
        raise AssertionError("the 30-call turn produced no rows: %s"
                             % json.dumps(state, ensure_ascii=False))
    wait_js(page, "document.querySelectorAll('.tool-card[data-status=\"running\"]').length === 0",
            timeout=90)
    rows = page.eval("window.__rows")
    times = [r["t"] for r in rows]
    total = (times[-1] - times[0]) if len(times) > 1 else 0
    # Node moves happen when a group body is created around the first row;
    # REBUILDS do not (a rebuilt row is a card the observer never saw).
    identity = page.eval(
        "(function(){var cards=document.querySelectorAll('.tool-card');var fresh=0;"
        "Array.prototype.forEach.call(cards,function(c){"
        "if(c.__qaSeq === undefined) fresh+=1;});"
        "return {cards: cards.length, fresh: fresh, moves: window.__rowRemoved};})()"
    )
    return {"rows": len(rows), "total_ms": total, "moves": identity["moves"],
            "cards": identity["cards"], "rebuilt": identity["fresh"],
            "wall_s": round(time.time() - started, 1)}


def wait_idle(page, timeout=30):
    """Wait until no turn is running (the send button counts as idle)."""
    page.wait(
        "(function(){var b=document.getElementById('send-btn');"
        "if(!b) return true;return (b.textContent||'').indexOf('Stop') === -1;})()",
        timeout=timeout,
    )
    time.sleep(0.15)


def perf_sidebar_fps(page, port, token):
    # Fill the sidebar the only way it fills: conversations that actually
    # exchanged a message. Empty rows from POST /api/sessions never reach the
    # list (measured: 10 created, "No conversations yet"), so a scroll over them would be a
    # measurement of nothing.
    page.wait(
        "(function(){var b=document.getElementById('send-btn');"
        "return !!b && (b.textContent||'').indexOf('Stop') === -1;})()",
        timeout=15,
    )
    # A shorter window on purpose: twelve real conversations must OVERFLOW the
    # list, or "scroll fps" measures a list that cannot scroll.
    page.call("Emulation.setDeviceMetricsOverride", width=1200, height=520,
              deviceScaleFactor=1, mobile=False)
    for i in range(12):
        wait_idle(page)
        page.eval("(function(){try{newSession();return 1}catch(e){return 0}})()")
        time.sleep(0.35)
        send_task(page, "hello %d" % i)
        time.sleep(0.8)
    wait_idle(page)
    page.goto(page.eval("location.href"))
    time.sleep(2.5)
    result = page.eval(
        "(function(){var el=document.getElementById('session-list');"
        "if(!el) return {error:'no #session-list'};"
        "var count=el.querySelectorAll('.row-item').length;"
        "el.scrollTop=0;var frames=0;var on=true;var t0=performance.now();"
        "(function f(){if(!on) return;frames++;requestAnimationFrame(f);})();"
        "return new Promise(function(resolve){var start=performance.now();"
        "(function step(){var now=performance.now();if(now-start>1500){on=false;"
        "var ms=now-start;resolve({fps: Math.round(frames/(ms/1000)*10)/10, ms: Math.round(ms),"
        "scrolled: el.scrollTop, rows: count,"
        "scrollable: el.scrollHeight > el.clientHeight + 1,"
        "scrollHeight: el.scrollHeight, clientHeight: el.clientHeight});return;}"
        "el.scrollTop += 28;requestAnimationFrame(step);})();});})()"
    )
    return result


def perf_idle_cpu(page, seconds=60):
    page.call("Performance.enable")
    first = page.call("Performance.getMetrics")["metrics"]
    time.sleep(seconds)
    second = page.call("Performance.getMetrics")["metrics"]
    def pick(metrics, name):
        for m in metrics:
            if m["name"] == name:
                return m["value"]
        return 0.0
    used = pick(second, "TaskDuration") - pick(first, "TaskDuration")
    return {"seconds": seconds, "task_seconds": round(used, 3),
            "cpu_percent": round(used / seconds * 100, 2)}


# --------------------------------------------------------------------------
# main
# --------------------------------------------------------------------------


def scenario_9_approval_geometry(smoke, ctx):
    """v3.0 R13-C-2: the card's own "Allow once" must be clickable.

    Measured, not eyeballed: the button's CENTRE has to hit the button itself
    (elementFromPoint), the card has to end above the sticky bar (no overlap),
    and a real click on it has to settle the approval. Both at 1440x900 and at a
    window narrow enough that the bar grows.
    """
    page = smoke.page
    # Scenario 8 leaves the stub in "this answer is too long" mode, which would
    # truncate this turn's reply before any tool call — a red here would then be
    # a leftover, not a regression. Same reset the perf block does.
    stub = ctx.get("stub")
    if stub is not None:
        with stub.lock:
            stub.truncate_next = 0
            stub.bulk_issued = 0
    open_workbench(page)
    fresh_conversation(page)
    # The QA config runs at full autonomy, where a high-risk call runs without
    # asking. A user who wants the card has to be at the balanced tier, so the
    # scenario sets it the way a user would (Settings -> Safety) and puts it back
    # afterwards. Without this the card never appears and the test would be
    # asserting on an empty page.
    page.eval(
        "(function(){return fetch('/api/settings',{method:'POST',"
        "headers:{'Content-Type':'application/json'},"
        "body:JSON.stringify({autonomy_level:'balanced',trust_mode:false})})"
        ".then(function(r){return r.json();});})()"
    )
    time.sleep(0.5)
    send_task(page, "APPROVE run the command")
    wait_js(page, "!!document.querySelector('.approval-card .approval-btn.approve')", timeout=60)
    # The bar slides in; measuring mid-animation reads a box that is still moving.
    time.sleep(0.6)

    probe = (
        "(function(){var card=document.querySelector('.approval-card .approval-btn.approve');"
        "var bar=document.querySelector('.approval-float');"
        "if(!card) return {missing:'card-button'};"
        "if(!bar||bar.classList.contains('hidden')) return {missing:'bar'};"
        "var r=card.getBoundingClientRect();var b=bar.getBoundingClientRect();"
        "var cx=r.left+r.width/2, cy=r.top+r.height/2;"
        "var hit=document.elementFromPoint(cx,cy);"
        "return {w:Math.round(r.width),h:Math.round(r.height),"
        "cardBottom:Math.round(r.bottom),barTop:Math.round(b.top),"
        "inView:r.top>=-1&&r.bottom<=window.innerHeight+1,"
        "hitSelf:!!(hit&&(hit===card||card.contains(hit))),"
        "hitWhat:hit?(hit.id||(hit.className&&hit.className.baseVal)||hit.className||hit.tagName):null};})()"
    )

    reports = []
    for label, (w, h) in (("1440x900", (1440, 900)), ("1180x720", (1180, 720))):
        page.call("Emulation.setDeviceMetricsOverride", width=w, height=h,
                  deviceScaleFactor=1, mobile=False)
        time.sleep(0.7)  # the resize handler re-reserves the space
        got = page.eval(probe)
        smoke.check(not got.get("missing"), "%s: %s" % (label, got.get("missing")))
        smoke.check(got["w"] > 20 and got["h"] > 10,
                    "%s: the card button has no size: %s" % (label, got))
        smoke.check(got["inView"],
                    "%s: the card button is outside the viewport: %s" % (label, got))
        smoke.check(got["hitSelf"],
                    "%s: something covers the card button — elementFromPoint returned %s "
                    "(card bottom %s, bar top %s)" % (label, got["hitWhat"], got["cardBottom"],
                                                      got["barTop"]))
        smoke.check(got["cardBottom"] <= got["barTop"] + 1,
                    "%s: the card overlaps the sticky bar: %s" % (label, got))
        reports.append("%s cardBottom=%d barTop=%d" % (label, got["cardBottom"], got["barTop"]))

    page.call("Emulation.clearDeviceMetricsOverride")

    # A click that lands is the point. Click the CARD's button, then require the
    # card to record the decision (its "Allow once" is gone).
    page.click("document.querySelector('.approval-card .approval-btn.approve')", settle=0.5)
    # The card keeps its button LABELS after a decision (they are disabled, and
    # "Allowed" is appended), so the settled signal is the card's own state class,
    # not the absence of the label.
    settled = page.wait(
        "(function(){var c=document.querySelector('.approval-card');if(!c) return true;"
        "return /approved|denied|failed|invalid/.test(c.className);})()",
        timeout=25,
    )
    smoke.check(bool(settled), "clicking the card's own Allow once did not settle the approval")
    # Put the tier back so a later scenario is not left asking.
    page.eval(
        "(function(){return fetch('/api/settings',{method:'POST',"
        "headers:{'Content-Type':'application/json'},"
        "body:JSON.stringify({autonomy_level:'full',trust_mode:true})})"
        ".then(function(r){return r.json();});})()"
    )
    return reports + ["the card's own button answered a real click"]


def scenario_10_strict_egress(smoke):
    """v3.0 R13-A, end to end: strict mode refuses a host that is not allowed.

    The whole stack is real — the running app, its tool, its client, the policy —
    and the refusal is read back from the app's own egress ring (the same lines
    that go to the log file). Nothing is sent to example.com: the decision happens
    before a connection.
    """
    page = smoke.page
    open_workbench(page)
    fresh_conversation(page)
    page.eval(
        "(function(){return fetch('/api/settings',{method:'POST',"
        "headers:{'Content-Type':'application/json'},"
        "body:JSON.stringify({net_mode:'strict'})}).then(function(r){return r.json();});})()"
    )
    time.sleep(0.5)
    before = page.eval("document.querySelectorAll('.tool-card').length")
    send_task(page, "STRICT fetch that page")
    wait_js(page, "document.querySelectorAll('.tool-card').length >= %d" % (before + 1),
            timeout=60)
    wait_js(page, "document.querySelectorAll('.tool-card[data-status=\"running\"]').length === 0",
            timeout=60)
    time.sleep(0.4)

    card = page.eval(
        "(function(){var c=document.querySelector('.tool-card[data-tool=\"fetch_page\"]');"
        "if(!c) return null;return {status:c.getAttribute('data-status'),"
        "text:(c.innerText||'').slice(0,400)};})()"
    )
    smoke.check(card is not None, "the fetch_page call never produced a card")
    smoke.check(card["status"] != "ok",
                "fetch_page to example.com succeeded in strict mode: %s" % (card,))
    # The card shows the call, not its error text (that goes back to the model);
    # what it does show is that the call came back failed. The message itself is
    # asserted below, from the app's own record of the decision.

    ring = page.eval("fetch('/api/net/egress').then(function(r){return r.json();})")
    lines = ring.get("lines") or []
    denies = [l for l in lines if "host=example.com" in l and "decision=deny" in l]
    smoke.check(bool(denies),
                "no refused line for example.com in the egress ring: %s" % (lines[-4:],))
    line = denies[-1]
    smoke.check("mode=strict" in line, "the line must say which tier refused it: %s" % (line,))
    smoke.check("origin=tool:fetch_page" in line,
                "the line must say who asked: %s" % (line,))
    smoke.check("allow = [\"example.com\"]" in line,
                "the refusal must carry the config line that would allow it: %s" % (line,))

    # Back to the default tier so a later run is not left in strict.
    page.eval(
        "(function(){return fetch('/api/settings',{method:'POST',"
        "headers:{'Content-Type':'application/json'},"
        "body:JSON.stringify({net_mode:'log'})}).then(function(r){return r.json();});})()"
    )
    return ["strict refused example.com (card status %s)" % card["status"],
            "egress line: %s" % line]


def tab_dom(page):
    """What the strip shows, and what the model thinks it shows.

    `tabs` counts the .ws-tab NODES (a leaving one still carries that class),
    `leaving` counts the ghosts, so tabs - leaving is the live strip.
    """
    return page.eval(
        "(function(){var all=document.querySelectorAll('#ws-tabs .ws-tab');"
        "var leaving=document.querySelectorAll('#ws-tabs .ws-tab-leaving');"
        "var model=null;try{model=window.CloseWorkspace.tabs().tabs.length;}catch(e){}"
        "return {tabs:all.length, leaving:leaving.length, model:model,"
        "menus:document.querySelectorAll('#ws-menu .ws-addmenu').length,"
        "expanded:(function(){var a=document.querySelector('.ws-tab-add');"
        "return a?a.getAttribute('aria-expanded'):null;})()};})()"
    )


def plus_center(page):
    """The + as the pointer sees it: centre x, right edge, and whether its own
    centre hit-tests back to itself."""
    return page.eval(
        "(function(){var a=document.querySelector('.ws-tab-add');if(!a) return null;"
        "var r=a.getBoundingClientRect();var p=document.getElementById('workspace')"
        ".getBoundingClientRect();"
        "var hit=document.elementFromPoint(r.left+r.width/2,r.top+r.height/2);"
        "return {x:Math.round(r.left+r.width/2),right:Math.round(r.right),"
        "panelRight:Math.round(p.right),w:Math.round(r.width),"
        "hit:!!(hit&&(hit===a||a.contains(hit)))};})()"
    )


def close_every_tab(page, guard=14):
    """Click each tab's own ×, waiting out the 120ms leave between clicks."""
    rounds = 0
    while tab_count(page) > 0 and rounds < guard:
        page.click("document.querySelector('#ws-tabs .ws-tab-x')", settle=0.3)
        rounds += 1
    time.sleep(0.5)
    return rounds


def scenario_11_tab_motion(smoke):
    """W3 (K-04): a tab's entrance and exit, sampled FRAME BY FRAME.

    A CSS rule that exists is not a motion that plays: this samples the real
    page's computed opacity/transform/max-width on requestAnimationFrame, then
    closes a tab and proves the node stayed in the DOM DURING the leave and was
    gone after it.
    """
    page = smoke.page
    reset_to_empty(page)
    # The sampler starts before the click, so the 140ms entrance is captured
    # from its first painted frame rather than inferred afterwards.
    page.eval(
        "(function(){window.__enter=[];var t0=performance.now();"
        "(function f(){var el=document.querySelector('#ws-tabs .ws-tab');"
        "if(el){var cs=getComputedStyle(el);"
        "window.__enter.push([Math.round(performance.now()-t0),parseFloat(cs.opacity),"
        "cs.transform,cs.maxWidth]);}"
        "if(performance.now()-t0<420) requestAnimationFrame(f);})();})()"
    )
    click_card(page, "browser", settle=0.0)
    time.sleep(0.8)
    enter = page.eval("window.__enter")
    smoke.check(len(enter) >= 4, "the enter sampler saw %d frames" % len(enter))
    ops = [row[1] for row in enter]
    mid = sorted({round(v, 3) for v in ops if 0.0 < v < 1.0})
    smoke.check(len(mid) >= 3,
                "a new tab must FADE IN: intermediate opacities %s (frames %s)" % (mid, ops))
    smoke.check(abs(ops[-1] - 1.0) < 0.01, "the tab never reached opacity 1: %s" % ops)
    transforms = {row[2] for row in enter}
    smoke.check(len(transforms) >= 2,
                "a new tab must MOVE (scaleX/translateY): one transform only (%s)"
                % (transforms,))
    widths = {row[3] for row in enter}
    smoke.check(len(widths) >= 3,
                "a new tab must GROW into its width: max-width values %s" % (widths,))

    # A second tab, so the strip (and the +) exists during the leave.
    open_menu(page)
    menu_entry(page, "files")
    time.sleep(0.6)
    base = tab_dom(page)
    smoke.check(base["tabs"] == 2, "two tabs are the leave baseline: %s" % base)
    target = page.eval(
        "(function(){var t=document.querySelectorAll('#ws-tabs .ws-tab')[0];"
        "return t?t.getAttribute('data-id'):null;})()"
    )
    smoke.check(bool(target), "the first tab has no data-id to follow")
    page.eval(
        "(function(){window.__leave=[];var id=%s;var t0=performance.now();"
        "(function f(){var node=document.querySelector(\"#ws-tabs .ws-tab[data-id='\"+id+\"']\");"
        "var leaving=document.querySelector('#ws-tabs .ws-tab-leaving');"
        "window.__leave.push([Math.round(performance.now()-t0),!!node,!!leaving,"
        "leaving?parseFloat(getComputedStyle(leaving).opacity):null]);"
        "if(performance.now()-t0<420) requestAnimationFrame(f);})();})()" % json.dumps(target)
    )
    page.click("document.querySelector('#ws-tabs .ws-tab-x')", settle=0.0)
    time.sleep(0.9)
    leave = page.eval("window.__leave")
    during = [row for row in leave if row[1] and row[2]]
    smoke.check(bool(during),
                "the closing tab was never observed in the DOM as .ws-tab-leaving: %s"
                % (leave[:6],))
    smoke.check(not leave[-1][1],
                "the closing tab is still in the DOM after the animation: %s" % (leave[-1:],))
    lops = sorted({round(row[3], 3) for row in during
                   if row[3] is not None and 0.0 < row[3] < 1.0})
    smoke.check(len(lops) >= 2,
                "the leaving tab must fade OUT: intermediate opacities %s" % (lops,))
    after = tab_dom(page)
    smoke.check(after["tabs"] == 1 and after["leaving"] == 0,
                "after the leave the strip holds one tab and no ghost: %s" % after)
    return ["enter frames=%d, intermediate opacities=%s" % (len(enter), mid),
            "enter transforms=%d distinct, max-widths=%d distinct"
            % (len(transforms), len(widths)),
            "leave: in DOM while leaving=%d frames, opacities=%s" % (len(during), lops),
            "leave: gone after the animation, tabs=%d" % after["tabs"]]


def scenario_12_menu_paths(smoke):
    """W3 (K-05): the + menu closes on ALL THREE paths, asserted on the DOM.

    The model flag was never the whole story: the menu is a node, and while the
    strip was rebuilt it could survive the flag. Each path below ends in one
    DOM assertion plus the + reporting itself collapsed.
    """
    page = smoke.page
    reset_to_empty(page)
    click_card(page, "browser")
    time.sleep(0.4)
    reports = []

    def opened():
        open_menu(page)
        state = tab_dom(page)
        smoke.check(state["menus"] == 1,
                    "the + must open exactly one menu, saw %s" % (state,))
        smoke.check(state["expanded"] == "true",
                    "the + must report aria-expanded=true, saw %s" % (state,))

    def closed(label):
        page.wait(JS["menu"] + " === 0", timeout=3)
        state = tab_dom(page)
        smoke.check(state["menus"] == 0,
                    "%s must take .ws-addmenu out of #ws-menu, saw %s" % (label, state))
        smoke.check(state["expanded"] == "false",
                    "%s must leave the + collapsed, saw %s" % (label, state))
        reports.append(label)

    # 1. the + again
    opened()
    page.click("document.querySelector('#ws-tabs .ws-tab-add')", settle=0.0)
    closed("clicking the + again")

    # 2. Escape
    opened()
    for kind in ("keyDown", "keyUp"):
        page.call("Input.dispatchKeyEvent", type=kind, key="Escape", code="Escape",
                  windowsVirtualKeyCode=27, nativeVirtualKeyCode=27)
    closed("Escape")

    # 3. a click anywhere else — the composer, which is outside both the strip
    # and the menu layer (clicking it only focuses the field; it sends nothing)
    opened()
    page.click(sel("#task-input"), settle=0.0)
    closed("a click outside")
    return ["%s -> 0 menus, aria-expanded=false" % r for r in reports]


def scenario_13_rapid_adds(smoke):
    """W3: five rapid adds, five rapid clicks on the +, then the empty state.

    The strip is reconciled now, so a burst must leave exactly the model's
    nodes behind — no duplicates, no nodes stuck halfway out — and the + must
    stay clickable while tabs animate.
    """
    page = smoke.page
    reset_to_empty(page)
    click_card(page, "browser")
    time.sleep(0.3)
    for _ in range(4):
        open_menu(page, settle=0.12)
        menu_entry(page, "browser", settle=0.12)
    time.sleep(0.6)
    burst = tab_dom(page)
    smoke.check(burst["tabs"] == 5 and burst["leaving"] == 0,
                "five adds must leave five tabs and no ghost nodes: %s" % (burst,))
    smoke.check(burst["model"] == burst["tabs"],
                "the strip and the model must agree: %s" % (burst,))

    # Five clicks on the + itself: odd, so it ends OPEN, with ONE menu.
    for _ in range(5):
        page.click("document.querySelector('#ws-tabs .ws-tab-add')", settle=0.05)
    time.sleep(0.4)
    clicked = tab_dom(page)
    smoke.check(clicked["menus"] == 1,
                "five clicks on the + must leave exactly one menu, saw %s" % (clicked,))
    smoke.check(clicked["expanded"] == "true",
                "five (odd) clicks must leave the + expanded: %s" % (clicked,))
    smoke.check(clicked["tabs"] == 5,
                "clicking the + must never change the tab count: %s" % (clicked,))
    page.click("document.querySelector('#ws-tabs .ws-tab-add')", settle=0.3)
    page.wait(JS["menu"] + " === 0", timeout=3)

    rounds = close_every_tab(page)
    cards = page.eval(JS["cards"])
    attached = page.eval(JS["emptyAttached"])
    views = page.eval(JS["views"])
    dom = tab_dom(page)
    smoke.check(cards == 6,
                "closing every tab must bring the six cards back, saw %d" % cards)
    smoke.check(attached, "#ws-empty must still be a child of #ws-body")
    smoke.check(views == PANEL_VIEWS,
                "the %d panel views must survive, saw %d" % (PANEL_VIEWS, views))
    smoke.check(dom["tabs"] == 0 and dom["leaving"] == 0,
                "no tab node and no ghost may survive the empty state: %s" % (dom,))
    return ["5 rapid adds -> tabs=%d model=%d ghost=%d"
            % (burst["tabs"], burst["model"], burst["leaving"]),
            "5 clicks on + -> menus=%d expanded=%s" % (clicked["menus"], clicked["expanded"]),
            "closed %d times -> cards=%d, views=%d, ghosts=%d"
            % (rounds, cards, views, dom["leaving"])]


def scenario_14_narrow_plus(smoke):
    """W3 (K-08): in a 320px panel the + must not drift.

    Two ways it could: the strip scrolls under it, or a leaving tab shrinks its
    own width inside the flex row. The + is sampled frame by frame across the
    close, and the strip is scrolled to its end.
    """
    page = smoke.page
    reset_to_empty(page)
    ensure_tabs(page, ["browser", "files", "terminal", "agents", "canvas", "sidechat",
                       "browser", "files"])
    time.sleep(0.4)
    smoke.check(tab_count(page) == 8, "expected 8 tabs, saw %d" % tab_count(page))
    view = page.eval("({w: window.innerWidth, h: window.innerHeight})")
    page.drag(sel("#ws-grip"), view["w"] - 320)
    time.sleep(0.6)
    panel = page.eval(
        "(function(){var p=document.getElementById('workspace');var r=p.getBoundingClientRect();"
        "return {w:Math.round(r.width),right:Math.round(r.right)};})()"
    )
    smoke.check(300 <= panel["w"] <= 340, "the panel did not land near 320px: %s" % (panel,))
    before = plus_center(page)
    smoke.check(before is not None and before["w"] > 8, "the + has no box: %s" % (before,))
    smoke.check(before["right"] <= panel["right"] + 1,
                "the + is outside the panel: %s vs %s" % (before, panel))

    # (i) a full strip that scrolls must not move the +
    page.eval("(function(){var s=document.querySelector('.ws-tabstrip');"
              "s.scrollLeft=s.scrollWidth;return s.scrollLeft;})()")
    time.sleep(0.3)
    scrolled = plus_center(page)
    page.eval("(function(){var s=document.querySelector('.ws-tabstrip');s.scrollLeft=0;return 1;})()")
    time.sleep(0.2)
    smoke.check(abs(scrolled["x"] - before["x"]) <= 1,
                "the + drifted %+dpx when the strip was scrolled to its end: %s -> %s"
                % (scrolled["x"] - before["x"], before, scrolled))

    # (ii) a tab leaving must not move it either
    page.eval(
        "(function(){window.__plus=[];var t0=performance.now();"
        "(function f(){var a=document.querySelector('.ws-tab-add');"
        "if(a){var r=a.getBoundingClientRect();"
        "window.__plus.push([Math.round(performance.now()-t0),"
        "Math.round(r.left+r.width/2)]);}else{"
        "window.__plus.push([Math.round(performance.now()-t0),null]);}"
        "if(performance.now()-t0<420) requestAnimationFrame(f);})();})()"
    )
    page.click("document.querySelector('#ws-tabs .ws-tab-x')", settle=0.0)
    time.sleep(0.9)
    samples = page.eval("window.__plus")
    xs = [row[1] for row in samples]
    smoke.check(None not in xs, "the + was removed during a close: %s" % (samples[:4],))
    drift = max(abs(x - before["x"]) for x in xs)
    smoke.check(drift <= 1,
                "the + drifted %dpx while a tab was leaving (x values %s)"
                % (drift, sorted(set(xs))))
    after = plus_center(page)
    smoke.check(after is not None and after["x"] == before["x"],
                "the + moved after the close: %s -> %s" % (before, after))
    smoke.check(after["hit"], "the + is not hittable at 320px: %s" % (after,))
    dom = tab_dom(page)
    smoke.check(dom["tabs"] == 7 and dom["leaving"] == 0,
                "one of eight tabs must be gone with no ghost: %s" % (dom,))
    return ["panel=%dpx, + x=%d (panel right %d)"
            % (panel["w"], before["x"], panel["right"]),
            "scroll to end: + x=%d (drift %+d)" % (scrolled["x"], scrolled["x"] - before["x"]),
            "leave animation: %d frames, max drift %dpx, tabs=7"
            % (len(samples), drift)]

def main(argv=None):
    parser = argparse.ArgumentParser(description="R12-D real-app smoke")
    parser.add_argument("--app", default=APP)
    parser.add_argument("--out", default=OUT)
    parser.add_argument("--only", type=int, default=0, help="run one scenario number")
    parser.add_argument("--no-perf", action="store_true")
    parser.add_argument("--keep", action="store_true")
    parser.add_argument("--root", default="/tmp/close-qa")
    args = parser.parse_args(argv)

    if not os.path.exists(args.app):
        print("no app at %s (cargo build -p close-gui)" % args.app)
        return 2
    if os.path.isdir(args.root) and not args.keep:
        shutil.rmtree(args.root, ignore_errors=True)
    for sub in ("home", "data", "workspace"):
        path = os.path.join(args.root, sub)
        if not os.path.isdir(path):
            os.makedirs(path)
    workspace = os.path.join(args.root, "workspace")
    with open(os.path.join(workspace, "qa-read.txt"), "w") as fh:
        fh.write("read me\n")
    with open(os.path.join(workspace, "qa-edited.txt"), "w") as fh:
        fh.write("one\ntwo\nthree\n")

    server, stub = start_stub(workspace)
    stub_port = server.server_address[1]
    app = App(args.app, os.path.join(args.root, "home"), os.path.join(args.root, "data"),
              workspace, stub_port, "qa-token")
    chrome = None
    try:
        app.start()
        chrome = Chrome(os.path.join(args.root, "chrome"))
        chrome.start()
        page = chrome.new_page(app.url(), width=1440, height=900)
        time.sleep(2.0)
        os.makedirs(args.out, exist_ok=True)
        smoke = Smoke(page, args.out)
        ctx = {"app_binary": args.app, "home": os.path.join(args.root, "home"),
               "data": os.path.join(args.root, "data"), "workspace": workspace,
               "stub_port": stub_port, "stub": stub, "chrome": chrome}

        scripts = [
            (1, "empty-workbench", lambda: scenario_1_empty(smoke), "empty-cards"),
            (2, "add-tabs", lambda: scenario_2_add_tabs(smoke), "add-tabs"),
            (3, "close-all-returns-cards", lambda: scenario_3_close_all(smoke), "close-all"),
            (4, "panel-motion", lambda: scenario_4_panel_motion(smoke), "panel-motion"),
            (5, "narrow-tabs", lambda: scenario_5_narrow(smoke), "narrow-tabs"),
            (6, "tool-rows", lambda: scenario_6_tool_rows(smoke), "tool-rows"),
            (7, "review-two-files", lambda: scenario_7_review(smoke, ctx), "review"),
            (8, "truncation-waits", lambda: scenario_8_truncation(smoke, ctx), "truncation"),
            # v3.0 R13-C-2: the approval card's own button, hit-tested.
            (9, "approval-geometry", lambda: scenario_9_approval_geometry(smoke, ctx), "approval-geometry"),
            # v3.0 R13-A: the strict tier refusing a real host, read from the ring.
            (10, "strict-egress", lambda: scenario_10_strict_egress(smoke), "strict-egress"),
            # v3.0 W3: the strip's motion and its interaction contract.
            (11, "tab-motion", lambda: scenario_11_tab_motion(smoke), "tab-motion"),
            (12, "menu-dismiss-paths", lambda: scenario_12_menu_paths(smoke), "menu-paths"),
            (13, "rapid-adds-and-empty", lambda: scenario_13_rapid_adds(smoke), "rapid-adds"),
            (14, "narrow-plus-fixed", lambda: scenario_14_narrow_plus(smoke), "narrow-plus"),
        ]
        for number, name, fn, shot in scripts:
            if args.only and args.only != number:
                continue
            smoke.run(number, name, fn, shot_name=shot)

        motion = []
        try:
            motion = collect_motion(smoke)
            print("OK   motion: " + ", ".join(motion))
        except AssertionError as err:
            print("RED  motion: %s" % err)

        perf = {}
        if not args.no_perf and not args.only:
            # A fresh app and a fresh conversation for the numbers: the
            # scenarios above leave panels open, modals up and a turn running,
            # and a timing measured on that state is not a timing.
            # Scenario 8 left the stub in "this budget is too small" mode; the
            # timing turn must start from a clean stub or every answer is
            # truncated and no tool ever runs.
            with stub.lock:
                stub.truncate_next = 0
                stub.bulk_issued = 0
            perf_app = App(args.app, os.path.join(args.root, "home-perf"),
                           os.path.join(args.root, "data-perf"), workspace,
                           stub_port, "qa-perf-token")
            perf_app.start()
            perf_page = chrome.new_page(perf_app.url(), width=1440, height=900)
            time.sleep(2.0)
            # Tab switching is measured on the SAME page that ran the
            # scenarios: it already holds eight tabs, and opening another eight
            # here only made the measurement slower to set up, not more real.
            open_workbench(page)
            ensure_tabs(page, ["browser", "files", "terminal", "agents", "canvas",
                               "sidechat", "browser", "files"])
            time.sleep(0.5)
            switch = perf_tab_switch(page)
            perf["tab_switch_ms"] = {"samples": switch,
                                     "max": max(switch) if switch else None,
                                     "worst_ok": bool(switch) and max(switch) < 100}
            print("%s tab switch (20x, 8 tabs): max %.1fms"
                  % ("OK  " if perf["tab_switch_ms"]["worst_ok"] else "RED ",
                     max(switch) if switch else -1))
            perf["tool_rows"] = perf_tool_rows(perf_page)
            perf["tool_rows"]["ok"] = (perf["tool_rows"]["cards"] >= 30
                                       and perf["tool_rows"]["total_ms"] < 500
                                       and perf["tool_rows"]["rebuilt"] == 0)
            print("%s 30 tool rows: %d inserts in %dms, cards=%d, rebuilt=%d, node moves=%d"
                  % ("OK  " if perf["tool_rows"]["ok"] else "RED ",
                     perf["tool_rows"]["rows"], perf["tool_rows"]["total_ms"],
                     perf["tool_rows"]["cards"], perf["tool_rows"]["rebuilt"],
                     perf["tool_rows"]["moves"]))
            fps = perf_sidebar_fps(perf_page, perf_app.port, perf_app.token)
            perf["sidebar"] = fps
            perf["sidebar"]["ok"] = (fps.get("fps", 0) >= 50 and fps.get("rows", 0) >= 10
                                     and fps.get("scrollable") is True)
            print("%s sidebar scroll: %sfps over %sms (%s rows)"
                  % ("OK  " if perf["sidebar"]["ok"] else "RED ",
                     fps.get("fps"), fps.get("ms"), fps.get("rows")))
            idle = perf_idle_cpu(perf_page, seconds=60)
            perf["idle"] = idle
            perf["idle"]["ok"] = idle["cpu_percent"] < 5.0
            print("%s idle %ds: %.2f%% CPU (%s task-seconds)"
                  % ("OK  " if perf["idle"]["ok"] else "RED ",
                     idle["seconds"], idle["cpu_percent"], idle["task_seconds"]))
            try:
                perf_page.close()
            except Exception:
                pass
            perf_app.stop()

        report = {"results": smoke.results, "motion": motion, "perf": perf,
                  "stub_requests": len(stub.requests)}
        with open(os.path.join(args.out, "report.json"), "w") as fh:
            json.dump(report, fh, indent=2, ensure_ascii=False)
        with open(os.path.join(args.out, "perf.json"), "w") as fh:
            json.dump(perf, fh, indent=2, ensure_ascii=False)
        red = [r for r in smoke.results if not r["ok"]]
        if perf:
            red += [k for k, v in perf.items() if isinstance(v, dict) and v.get("ok") is False]
        print("")
        print("%d/%d scenarios green, %d red; perf red: %s"
              % (len(smoke.results) - len([r for r in smoke.results if not r["ok"]]),
                 len(smoke.results), len([r for r in smoke.results if not r["ok"]]),
                 [k for k, v in perf.items() if isinstance(v, dict) and v.get("ok") is False]))
        return 0 if not red else 1
    finally:
        if chrome is not None:
            try:
                chrome.stop()
            except Exception:
                pass
        app.stop()
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())

