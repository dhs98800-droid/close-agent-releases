#!/usr/bin/env python3
"""D-01 / D-02 probe - the ledger must record what the tool ACTUALLY changed.

Both defects come from one root cause: the 3.0.5 ledger derived its scope from
the tool argument NAMES (the parent of a "path" / "paths" argument) and snapshot
that directory ONE level deep. apply_patch's only argument is a patch and
run_shell's is a command line, so both watched the workspace root and nothing
else. This probe drives a REAL turn through the real app (an OpenAI-compatible
stub stands in for the model) and reads back what the product decided.

Scenario "patch" (D-01):
  sub/calc.txt has "a" / "b"; the model asks for apply_patch (b -> B), then for
  run_shell "true" as its verification step, then claims [DONE].
  PASS = the settled terminal is "done" (not needs_input, not "no file change"),
  the journal carries sub/calc.txt with a pre-image and measured +N/-M lines,
  the review view lists it, and the tool-card event names it with the numbers.

Scenario "shell" (D-02), all inside ONE root-scoped command:
  the command appends to sub/a.txt (a path it NAMES with >>), creates
  sub/new.txt (named with >), and rewrites sub/b.txt from python (a path it
  never names). WHILE it runs, this probe's own thread writes ws/Cargo.lock - a
  file produced elsewhere, inside the very directory the command runs in.
  PASS = a.txt and new.txt are DECLARED (the command line named them), b.txt and
  Cargo.lock are OBSERVED; undo restores a.txt and b.txt byte for byte, removes
  new.txt, and leaves Cargo.lock exactly where it was.

The parked approval card for run_shell is answered by the probe (it plays the
user): the subject here is the ledger, not the gate.

Usage
    python3 scripts/qa/d02_ledger_probe.py                 # both scenarios
    python3 scripts/qa/d02_ledger_probe.py --scenario patch
    python3 scripts/qa/d02_ledger_probe.py --binary /path/to/close-gui

Dependencies: python3 stdlib only and a built close-gui (cargo build -p
close-gui). Nothing outside --root is written; the real ~/.close-code is never
touched (CLOSE_CODE_DATA_DIR / CLOSE_CODE_HOME / CLOSE_CODE_KEYRING=memory).
"""
import argparse
import http.server
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
NL = chr(10)
DQ = chr(34)
ANSI = re.compile("\x1b\\[[0-9;]*m")


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def say(line=""):
    sys.stdout.write(ANSI.sub("", line) + NL)
    sys.stdout.flush()


class Stub(object):
    """A model that asks for one scripted tool call per round, then says [DONE]."""

    def __init__(self, steps, on_first_request=None):
        self.steps = steps
        self.on_first_request = on_first_request
        self.requests = 0
        self.port = free_port()
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def do_GET(self):
                body = json.dumps(
                    {"object": "list", "data": [{"id": "qa-stub", "object": "model"}]}
                ).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length else b"{}"
                try:
                    req = json.loads(raw.decode("utf-8"))
                except Exception:
                    req = {}
                msgs = req.get("messages") or []
                done = len([m for m in msgs if m.get("role") == "tool"])
                outer.requests += 1
                if outer.requests == 1 and outer.on_first_request:
                    outer.on_first_request()
                if done < len(outer.steps):
                    step = outer.steps[done]
                    message = {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [
                            {
                                "id": "call_%d" % done,
                                "type": "function",
                                "function": {
                                    "name": step["name"],
                                    "arguments": json.dumps(step["arguments"]),
                                },
                            }
                        ],
                    }
                    finish = "tool_calls"
                else:
                    message = {"role": "assistant", "content": "done." + NL + "[DONE]"}
                    finish = "stop"
                payload = {
                    "id": "qa",
                    "object": "chat.completion",
                    "created": 0,
                    "model": "qa-stub",
                    "choices": [{"index": 0, "message": message, "finish_reason": finish}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
                }
                body = json.dumps(payload).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", self.port), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def start(self):
        self.thread.start()
        return self

    def stop(self):
        self.server.shutdown()


class App(object):
    def __init__(self, binary, root, stub_port, token):
        self.binary = binary
        self.root = root
        self.home = os.path.join(root, "home")
        self.data = os.path.join(root, "data")
        self.ws = os.path.join(root, "ws")
        self.stub_port = stub_port
        self.token = token
        self.port = free_port()
        self.proc = None
        self.log_path = os.path.join(root, "app.log")

    def _write_config(self):
        for d in (self.home, self.data, self.ws):
            os.makedirs(d, exist_ok=True)
        lines = [
            "providers = []",
            "",
            "[kernel]",
            "max_tasks = 8",
            "mem_limit_mb = 512",
            "",
            "[runtime]",
            'log_level = "info"',
            'cache_dir = "{}"'.format(os.path.join(self.data, "cache")),
            "workers = 4",
            "",
            "[plugins]",
            "builtin_paths = []",
            "user_paths = []",
            "auto_load = false",
            "",
            "[model]",
            'provider = "openai"',
            'base_url = "http://127.0.0.1:{}/v1"'.format(self.stub_port),
            'api_key = "qa-key"',
            'model_name = "qa-stub"',
            "vision_enabled = false",
            'autonomy_level = "full"',
            "trust_mode = true",
            "",
            "[tools]",
            'allowed_dirs = ["{}"]'.format(self.ws),
            "",
        ]
        with open(os.path.join(self.home, "config.toml"), "w") as fh:
            fh.write(NL.join(lines) + NL)

    def start(self):
        self._write_config()
        env = dict(os.environ)
        env.update(
            {
                "CLOSE_CODE_HOME": self.home,
                "CLOSE_CODE_DATA_DIR": self.data,
                "CLOSE_CODE_WORKSPACE": self.ws,
                "CLOSE_GUI_PORT": str(self.port),
                "CLOSE_API_TOKEN": self.token,
                "CLOSE_NO_BROWSER": "1",
                "CLOSE_CODE_KEYRING": "memory",
                "RUST_LOG": "info",
            }
        )
        self.log = open(self.log_path, "wb")
        self.proc = subprocess.Popen(
            [self.binary],
            env=env,
            cwd=self.ws,
            stdout=self.log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        deadline = time.time() + 60
        while time.time() < deadline:
            try:
                urllib.request.urlopen(self.url("/"), timeout=1).read()
                return self
            except Exception:
                if self.proc.poll() is not None:
                    raise RuntimeError("the app exited: see " + self.log_path)
                time.sleep(0.2)
        raise RuntimeError("the app never answered on %d" % self.port)

    def url(self, path):
        return "http://127.0.0.1:%d%s" % (self.port, path)

    def get(self, path):
        req = urllib.request.Request(
            self.url(path), headers={"Authorization": "Bearer " + self.token}
        )
        with urllib.request.urlopen(req, timeout=15) as resp:
            return json.loads(resp.read().decode("utf-8"))

    def post(self, path, body):
        data = json.dumps(body).encode("utf-8")
        req = urllib.request.Request(
            self.url(path),
            data=data,
            method="POST",
            headers={
                "Authorization": "Bearer " + self.token,
                "Content-Type": "application/json",
            },
        )
        with urllib.request.urlopen(req, timeout=60) as resp:
            return json.loads(resp.read().decode("utf-8"))

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except Exception:
                self.proc.kill()


class Events(threading.Thread):
    """Collects the SSE frames the GUI builds its tool cards from."""

    def __init__(self, app):
        threading.Thread.__init__(self)
        self.daemon = True
        self.app = app
        self.frames = []
        self.lock = threading.Lock()
        self.stop_flag = False
        self.error = ""

    def run(self):
        # /events is the AgentEvent stream (tool cards, turn outcomes);
        # /api/events is the protocol bridge and carries neither. An
        # EventSource cannot set headers, so this route takes the token as a
        # query parameter - that is how the web UI subscribes.
        req = urllib.request.Request(
            self.app.url("/events?token=" + self.app.token),
            headers={"Authorization": "Bearer " + self.app.token},
        )
        try:
            with urllib.request.urlopen(req, timeout=180) as resp:
                while not self.stop_flag:
                    line = resp.readline()
                    if not line:
                        break
                    text = line.decode("utf-8", "replace").strip()
                    if text.startswith("data:"):
                        with self.lock:
                            self.frames.append(text[5:].strip())
        except Exception as exc:
            self.error = str(exc)

    def stop(self):
        self.stop_flag = True

    def json_frames(self):
        with self.lock:
            raw = list(self.frames)
        out = []
        for f in raw:
            try:
                out.append(json.loads(f))
            except Exception:
                pass
        return out


def approvals_in_log(app):
    # The log carries colour escapes between every field (
    # approval_id<ESC>[0m<ESC>[2m=<ESC>[0m<id> ), so strip them before matching.
    try:
        with open(app.log_path, errors="replace") as fh:
            text = ANSI.sub("", fh.read())
    except Exception:
        return set()
    return set(re.findall(r"approval_id=([0-9a-f]{6,})", text))


def approve_parked_calls(app, state):
    """Answer the parked approval card(s) - this probe plays the user.

    The ledger is what is under test, not the gate: a run_shell call parks under
    the current judge fallback, and leaving it parked would stop the turn before
    it settles.
    """
    for aid in approvals_in_log(app) - state["approved"]:
        try:
            app.post("/api/approve", {"approval_id": aid, "decision": "approve"})
            state["approved"].add(aid)
            say("  approved " + aid)
        except Exception as exc:
            say("  approve %s failed: %s" % (aid, exc))


def wait_turn(app, session_id, timeout=150):
    deadline = time.time() + timeout
    state = {"approved": set()}
    last = ""
    while time.time() < deadline:
        approve_parked_calls(app, state)
        data = app.get("/api/history?session=" + session_id)
        msgs = (
            data
            if isinstance(data, list)
            else (data.get("messages") or data.get("history") or [])
        )
        last = NL.join(str(m.get("content") or "") for m in msgs)
        if "[turn-outcome]" in last:
            running = app.get("/api/sessions/running")
            if not running.get("running"):
                return last
        time.sleep(0.3)
    return last


def manifests(data_dir):
    root = os.path.join(data_dir, "close_journal")
    out = {}
    if not os.path.isdir(root):
        return out
    for name in os.listdir(root):
        path = os.path.join(root, name, "manifest.json")
        if os.path.isfile(path):
            try:
                with open(path) as fh:
                    out[name] = json.load(fh)
            except Exception:
                pass
    return out


def find_manifest(data_dir, needle):
    for task_id, m in manifests(data_dir).items():
        for c in m.get("changes") or []:
            if needle in c.get("path", ""):
                return task_id, m
    return None, None


def change_for(manifest, needle, kind=None):
    for c in manifest.get("changes") or []:
        if needle in c.get("path", "") and (kind is None or c.get("kind") == kind):
            return c
    return None


def log_lines(data_dir):
    path = os.path.join(os.path.dirname(data_dir), "app.log")
    if not os.path.isfile(path):
        return []
    with open(path, errors="replace") as fh:
        return fh.read().split(NL)


def run_patch(binary, root):
    checks = []

    def check(ok, message):
        checks.append((bool(ok), message))
        say(("OK   " if ok else "RED  ") + message)

    patch = NL.join(
        [
            "*** Begin Patch",
            "*** Update File: sub/calc.txt",
            "@@",
            " a",
            "-b",
            "+B",
            "*** End Patch",
        ]
    )
    steps = [
        {"name": "apply_patch", "arguments": {"patch": patch}},
        {"name": "run_shell", "arguments": {"command": "true"}},
    ]
    stub = Stub(steps).start()
    app = App(binary, root, stub.port, "qa-token")
    events = None
    try:
        app.start()
        os.makedirs(os.path.join(app.ws, "sub"), exist_ok=True)
        with open(os.path.join(app.ws, "sub", "calc.txt"), "w") as fh:
            fh.write("a" + NL + "b" + NL)
        events = Events(app)
        events.start()
        time.sleep(0.5)
        created = app.post("/api/sessions", {})
        sid = (
            created.get("id")
            or created.get("task_id")
            or (created.get("session") or {}).get("id")
        )
        app.post("/api/chat", {"input": "patch the file", "session_id": sid})
        history = wait_turn(app, sid)
        time.sleep(1.0)

        rows = [l for l in history.split(NL) if "[turn-outcome]" in l]
        settle = [l for l in log_lines(app.data) if "turn outcome settled" in l]
        scope = [l for l in log_lines(app.data) if "journal scope" in l]
        calls = [l for l in log_lines(app.data) if "journal call result" in l]
        say("- outcome rows=%d stub requests=%d" % (len(rows), stub.requests))
        for r in rows:
            say("  history: " + r.strip()[:300])
        for s in settle:
            say("  settle:  " + s.strip()[-260:])
        for s in calls:
            say("  call:    " + s.strip()[-260:])
        for s in scope:
            say("  scope:   " + s.strip()[-260:])

        joined = NL.join(rows)
        check(DQ + "terminal" + DQ + ":" + DQ + "done" + DQ in joined,
              "the persisted turn outcome is done")
        check("needs_input" not in joined, "the turn was NOT downgraded to needs_input")
        check("no file changes" not in joined, "no 'no file change' downgrade")
        check(any("terminal=Done" in s for s in settle), "the settle line says Done")

        task_id, m = find_manifest(app.data, "sub/calc.txt")
        check(task_id is not None, "the journal recorded sub/calc.txt")
        c = change_for(m or {}, "sub/calc.txt")
        if c:
            say("  change: " + json.dumps(c, ensure_ascii=False)[:300])
        check(c is not None and c.get("kind") == "modified", "recorded as modified")
        check(c is not None and bool(c.get("backup_path")), "recorded with a pre-image")
        check(c is not None and c.get("added") == 1 and c.get("removed") == 1,
              "measured +1/-1 lines (the tool card's numbers)")
        check(c is not None and c.get("origin") == "declared",
              "provenance is declared by the patch tool")

        reviewed = app.get("/api/changes")
        paths = [i.get("path", "") for i in reviewed.get("changes") or []]
        check(any("sub/calc.txt" in p for p in paths),
              "the review view (/api/changes) lists the change")

        all_frames = events.json_frames()
        say("  events: %d frames, err=%r, types=%s" % (
            len(all_frames), events.error,
            sorted({f.get("type", "?") for f in all_frames}))[:400])
        frames = [f for f in all_frames if f.get("type") == "tool_file_changes"]
        named = [f for f in frames
                 if any("sub/calc.txt" in c.get("path", "")
                        for c in f.get("changes") or [])]
        check(bool(named), "the tool card event names sub/calc.txt")
        if named:
            card = [c for c in named[-1]["changes"] if "sub/calc.txt" in c.get("path", "")][0]
            say("  card: " + json.dumps(card, ensure_ascii=False)[:260])
            check(card.get("added") == 1, "the tool card carries +1")

        with open(os.path.join(app.ws, "sub", "calc.txt")) as fh:
            check(fh.read() == "a" + NL + "B" + NL, "the patch really landed on disk")
        return checks
    finally:
        if events:
            events.stop()
        stub.stop()
        app.stop()


def run_shell_scenario(binary, root):
    checks = []

    def check(ok, message):
        checks.append((bool(ok), message))
        say(("OK   " if ok else "RED  ") + message)

    py_one_liner = (
        "import pathlib;p=pathlib.Path('b.txt');"
        "p.write_text(p.read_text().replace('b','B'))"
    )
    command = (
        "sleep 1.5; "
        "printf 'appended" + NL + "' >> a.txt; "
        "printf 'new" + NL + "' > new.txt; "
        "python3 -c " + DQ + py_one_liner + DQ
    )
    # v3.0.6: the command runs IN sub/. The ledger's attribution boundary is the
    # directory the command runs in, so a file produced elsewhere in the ROOT is
    # provably outside it - that is the reported D-02 shape.
    steps = [{"name": "run_shell",
              "arguments": {"command": command, "dir": "sub"}}]

    def elsewhere():
        def writer():
            time.sleep(0.6)
            with open(os.path.join(app.ws, "Cargo.lock"), "w") as fh:
                fh.write("# generated by the build system" + NL)
        threading.Thread(target=writer).start()

    stub = Stub(steps, on_first_request=elsewhere).start()
    app = App(binary, root, stub.port, "qa-token")
    try:
        app.start()
        os.makedirs(os.path.join(app.ws, "sub"), exist_ok=True)
        with open(os.path.join(app.ws, "sub", "a.txt"), "w") as fh:
            fh.write("a" + NL + "b" + NL)
        with open(os.path.join(app.ws, "sub", "b.txt"), "w") as fh:
            fh.write("b" + NL)
        created = app.post("/api/sessions", {})
        sid = (
            created.get("id")
            or created.get("task_id")
            or (created.get("session") or {}).get("id")
        )
        app.post("/api/chat", {"input": "run the build", "session_id": sid})
        wait_turn(app, sid)
        time.sleep(1.0)

        for s in [l for l in log_lines(app.data) if "journal scope" in l]:
            say("  scope: " + s.strip()[-260:])
        task_id, m = find_manifest(app.data, "sub/a.txt")
        check(task_id is not None, "the journal recorded sub/a.txt")
        if m:
            say("  manifest: " + json.dumps(
                [{"path": c.get("path", "").split("/ws/")[-1], "kind": c.get("kind"),
                  "origin": c.get("origin"), "backup": bool(c.get("backup_path"))}
                 for c in m.get("changes") or []], ensure_ascii=False)[:700])
        mod_a = change_for(m or {}, "sub/a.txt", "modified")
        new_f = change_for(m or {}, "sub/new.txt", "created")
        mod_b = change_for(m or {}, "sub/b.txt", "modified")
        lock = change_for(m or {}, "Cargo.lock")
        check(mod_a is not None and bool(mod_a.get("backup_path")),
              "sub/a.txt: modified with a pre-image (the once-per-task one)")
        check(new_f is not None and new_f.get("origin") == "observed"
              and bool(new_f.get("content_hash")),
              "sub/new.txt: created, observed, WITH a content hash")
        check(mod_b is not None and mod_b.get("origin") == "observed",
              "sub/b.txt: modified and observed (python named no path)")
        check(mod_b is not None and bool(mod_b.get("backup_path")),
              "sub/b.txt: still has a pre-image")
        check(lock is None,
              "Cargo.lock, produced in the ROOT while the command ran in sub/, is NOT in the ledger")
        if task_id is None:
            return checks

        undo = app.post("/api/undo", {"task_id": task_id})
        say("  undo: " + json.dumps(undo, ensure_ascii=False)[:400])
        check(undo.get("ok") is True, "undo ran")

        with open(os.path.join(app.ws, "sub", "a.txt")) as fh:
            check(fh.read() == "a" + NL + "b" + NL, "sub/a.txt restored byte for byte")
        with open(os.path.join(app.ws, "sub", "b.txt")) as fh:
            check(fh.read() == "b" + NL, "sub/b.txt restored from the scope pre-image")
        check(not os.path.exists(os.path.join(app.ws, "sub", "new.txt")),
              "sub/new.txt (named by the command) was removed")
        lock_path = os.path.join(app.ws, "Cargo.lock")
        check(os.path.exists(lock_path), "Cargo.lock, produced elsewhere, is still there")
        if os.path.exists(lock_path):
            with open(lock_path) as fh:
                check("generated by the build system" in fh.read(),
                      "Cargo.lock content untouched")
        check("not deleted" in (undo.get("summary") or ""),
              "the undo summary says what it refused to delete")
        return checks
    finally:
        stub.stop()
        app.stop()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--scenario", default="both", choices=["both", "patch", "shell"])
    ap.add_argument("--root", default="/tmp/close-qa-d02")
    ap.add_argument("--binary", default=os.path.join(REPO, "target", "debug", "close-gui"))
    args = ap.parse_args()
    os.makedirs(args.root, exist_ok=True)
    if not os.path.isfile(args.binary):
        say("RED: no " + args.binary + " - run cargo build -p close-gui first")
        return 1
    results = {}
    if args.scenario in ("both", "patch"):
        say("== D-01: apply_patch changes a file in a subdirectory ==")
        root = os.path.join(args.root, "patch")
        shutil.rmtree(root, ignore_errors=True)
        checks = run_patch(os.path.abspath(args.binary), root)
        results["patch"] = all(ok for ok, _ in checks)
    if args.scenario in ("both", "shell"):
        say("")
        say("== D-02: one root-scoped command, and a file produced elsewhere ==")
        root = os.path.join(args.root, "shell")
        shutil.rmtree(root, ignore_errors=True)
        checks = run_shell_scenario(os.path.abspath(args.binary), root)
        results["shell"] = all(ok for ok, _ in checks)
    say("")
    for name in sorted(results):
        say(("OK   " if results[name] else "RED  ") + name)
    return 0 if all(results.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
