#!/usr/bin/env python3
"""D-01 probe - a turn whose only outcome is a FAILED tool must settle failed/tool.

Before R14-A the evidence record had two channels (files, commands). A refused
write produces neither, so the turn looked like a pure answer and was reported
Done: a green card saying Done over an empty evidence panel, while the tool card
in the same conversation said status=error. QA found it with a script in /tmp,
which is not a place a repo can rely on (R14-H).

What it does, per scenario:
  1. starts the app on an isolated data dir, with a local model stub that asks
     for ONE write_file and then claims [DONE];
  2. makes that write fail - a 0500 directory, or a path outside the workspace
     roots, which the sandbox refuses;
  3. reads back what the product decided: the persisted turn outcome row (R4-B
     puts it in the transcript) and the settle line in the app log.

Pass = the turn is TERMINAL failed in the tool stage, the failure is in the
evidence (failures=1, files=0, commands=0), and no settle line says done.

Usage
    python3 scripts/qa/b4_probe.py
    python3 scripts/qa/b4_probe.py --scenario readonly
    python3 scripts/qa/b4_probe.py --scenario sandbox --root /tmp/close-qa-b4

Dependencies: python3 stdlib only, a built target/debug/close-gui.
"""
import argparse
import http.server
import json
import os
import shutil
import socket
import sys
import threading
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(REPO, "scripts"))
import smoke  # noqa: E402

NL = chr(10)


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class Stub(object):
    """A model that asks for ONE write_file, then claims [DONE]."""

    def __init__(self, path, content):
        self.path = path
        self.content = content
        self.requests = 0
        self.port = free_port()
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length else b"{}"
                outer.requests += 1
                try:
                    req = json.loads(raw.decode("utf-8"))
                except Exception:
                    req = {}
                messages = req.get("messages") or []
                asked = any(m.get("role") == "tool" for m in messages)
                if asked:
                    message = {"role": "assistant", "content": "[DONE]"}
                    finish = "stop"
                else:
                    args = json.dumps({"path": outer.path, "content": outer.content})
                    message = {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{"id": "call_1", "type": "function",
                                        "function": {"name": "write_file",
                                                     "arguments": args}}],
                    }
                    finish = "tool_calls"
                payload = {"id": "qa", "object": "chat.completion", "created": 0,
                           "model": "qa-stub",
                           "choices": [{"index": 0, "message": message,
                                        "finish_reason": finish}],
                           "usage": {"prompt_tokens": 10, "completion_tokens": 5,
                                     "total_tokens": 15}}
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


def get_json(url, token):
    req = urllib.request.Request(url, headers={"Authorization": "Bearer " + token})
    with urllib.request.urlopen(req, timeout=10) as resp:
        return json.loads(resp.read().decode("utf-8"))


def post_json(url, token, body):
    data = json.dumps(body).encode("utf-8")
    req = urllib.request.Request(url, data=data, method="POST",
                                 headers={"Authorization": "Bearer " + token,
                                          "Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def history_text(port, token, session):
    data = get_json("http://127.0.0.1:%d/api/history?session=%s" % (port, session), token)
    if isinstance(data, list):
        msgs = data
    else:
        msgs = data.get("messages") or data.get("history") or []
    return NL.join(str(m.get("content") or "") for m in msgs)


def log_text(data):
    out = []
    for root, _dirs, files in os.walk(data):
        for name in files:
            try:
                with open(os.path.join(root, name), errors="replace") as fh:
                    out.append(fh.read())
            except Exception:
                pass
    return NL.join(out)


def wait_turn(port, token, session, timeout=90):
    deadline = time.time() + timeout
    while time.time() < deadline:
        text = history_text(port, token, session)
        if "[turn-outcome]" in text:
            running = get_json("http://127.0.0.1:%d/api/sessions/running" % port, token)
            if not (running.get("running") or []):
                return text
        time.sleep(0.5)
    return history_text(port, token, session)


def run_scenario(name, target, prepare):
    root = os.path.join(os.environ.get("B4_ROOT", "/tmp/close-qa-b4"), name)
    shutil.rmtree(root, ignore_errors=True)
    data = os.path.join(root, "data")
    home = os.path.join(root, "home")
    ws = os.path.join(root, "ws")
    os.makedirs(ws)
    binary = os.path.join(REPO, "target", "debug", "close-gui")
    if not os.path.exists(binary):
        print("RED: no %s - run cargo build --workspace --bins first" % binary)
        return False
    stub = Stub(target, "hello").start()
    token = "b4-token"
    app = smoke.App(binary, home, data, ws, stub.port, token)
    try:
        app.start()
        prepare(ws)
        created = post_json("http://127.0.0.1:%d/api/sessions" % app.port, token, {})
        sid = created.get("id") or created.get("task_id") or (created.get("session") or {}).get("id")
        if not sid:
            print("RED: could not create a session: %s" % json.dumps(created))
            return False
        # /api/chat takes {input, mode, attachments, session_id}.
        post_json("http://127.0.0.1:%d/api/chat" % app.port, token,
                  {"input": "write the file", "session_id": sid})
        text = wait_turn(app.port, token, sid)
        log = log_text(data)
        rows = [l for l in text.split(NL) if "[turn-outcome]" in l]
        settled = [l for l in log.split(NL) if "turn outcome settled" in l]
        print("- %s: outcome rows=%d, stub requests=%d" % (name, len(rows), stub.requests))
        if rows:
            print("   history: %s" % rows[-1].strip()[:240])
        if settled:
            print("   log:     %s" % settled[-1].strip()[-240:])
        joined = NL.join(rows)
        ok = True
        if chr(34) + "terminal" + chr(34) + ":" + chr(34) + "failed" + chr(34) not in joined:
            print("   RED: the persisted outcome is not failed")
            ok = False
        if chr(34) + "stage" + chr(34) + ":" + chr(34) + "tool" + chr(34) not in joined:
            print("   RED: the persisted outcome is not in the tool stage")
            ok = False
        joined_log = NL.join(settled)
        if "terminal=Failed" not in joined_log:
            print("   RED: the app log has no terminal=Failed settle line")
            ok = False
        if "failures=1" not in joined_log:
            print("   RED: the failure is not in the evidence (failures=1)")
            ok = False
        if "terminal=Done" in joined_log:
            print("   RED: a settle line still says the turn was done")
            ok = False
        return ok
    finally:
        stub.stop()
        app.stop()


def fail_by_readonly(ws):
    ro = os.path.join(ws, "ro")
    os.makedirs(ro)
    os.chmod(ro, 0o500)


def fail_by_sandbox(ws):
    outside = os.path.join(os.path.dirname(ws), "outside.txt")
    if os.path.exists(outside):
        os.remove(outside)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--scenario", default="both",
                    choices=["both", "readonly", "sandbox"])
    ap.add_argument("--root", default="/tmp/close-qa-b4")
    args = ap.parse_args()
    os.environ["B4_ROOT"] = args.root
    os.makedirs(args.root, exist_ok=True)
    results = {}
    if args.scenario in ("both", "readonly"):
        results["readonly"] = run_scenario(
            "readonly", os.path.join(args.root, "readonly", "ws", "ro", "x.txt"),
            fail_by_readonly)
    if args.scenario in ("both", "sandbox"):
        results["sandbox"] = run_scenario(
            "sandbox", os.path.join(args.root, "sandbox", "outside.txt"),
            fail_by_sandbox)
    for name in sorted(results):
        print("%s %s" % ("OK  " if results[name] else "RED ", name))
    return 0 if all(results.values()) else 1


if __name__ == "__main__":
    sys.exit(main())

