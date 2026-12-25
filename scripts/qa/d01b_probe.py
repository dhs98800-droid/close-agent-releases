#!/usr/bin/env python3
"""D-01b probe - a local model that IGNORES stream=true must not lose its tool call.

W2/K-03. A local server (llama.cpp, vLLM, LM Studio, a proxy) can answer a
`stream: true` request with a PLAIN JSON body - HTTP 200,
`Content-Type: application/json` - carrying a perfectly normal
`choices[0].message.tool_calls`. The live path sees "not SSE" and degrades to
`chat()`; before the fix it forwarded only that answer's TEXT, so an answer that
was a pure tool call arrived at the agent as nothing at all. The turn spun with
no tool executed: no file written, no error, no result.

What it does:
  1. starts the app on an isolated data dir (smoke.App: CLOSE_CODE_DATA_DIR,
     CLOSE_CODE_HOME, CLOSE_CODE_KEYRING=memory - never ~/.close-code);
  2. points it at a stub that ALWAYS answers `application/json`, even for
     `stream: true`, asking for ONE `write_file` that creates a marker inside
     the workspace, then claiming `[DONE]` once the tool result comes back;
  3. reads back what the product did: the marker on disk, the follow-up request
     that carries the `role: tool` message (proof the tool ACTUALLY ran), and
     the persisted turn outcome.

Pass = the stream was requested, the marker exists with the right bytes, the
model was asked again WITH a tool result, that result is not a failure, and no
turn outcome / settle line says failed in the tool stage.

Usage
    python3 scripts/qa/d01b_probe.py
    python3 scripts/qa/d01b_probe.py --root /tmp/close-qa-d01b --out /tmp/d01b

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
    """A model that ignores stream=true (always JSON) and asks for ONE write_file."""

    def __init__(self, path, content):
        self.path = path
        self.content = content
        self.requests = 0
        self.saw_stream = False
        self.tool_results = []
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
                if req.get("stream"):
                    outer.saw_stream = True
                messages = req.get("messages") or []
                tool_msgs = [m for m in messages if m.get("role") == "tool"]
                if tool_msgs:
                    last = tool_msgs[-1].get("content")
                    outer.tool_results.append(last if isinstance(last, str)
                                              else json.dumps(last))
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
                # ALWAYS a normal, NON-streaming body - this is the whole point.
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


def wait_turn(port, token, session, marker, stub, timeout=120):
    deadline = time.time() + timeout
    text = ""
    while time.time() < deadline:
        text = history_text(port, token, session)
        done = os.path.exists(marker) and stub.tool_results and "[turn-outcome]" in text
        if done:
            running = get_json("http://127.0.0.1:%d/api/sessions/running" % port, token)
            if not (running.get("running") or []):
                return text
        time.sleep(0.5)
    return history_text(port, token, session)


def check(ok, message, detail=None):
    print("%s %s" % ("OK  " if ok else "RED ", message))
    if detail:
        print("   %s" % detail)
    return ok


def run(root, binary, out_dir):
    shutil.rmtree(root, ignore_errors=True)
    data = os.path.join(root, "data")
    home = os.path.join(root, "home")
    ws = os.path.join(root, "ws")
    os.makedirs(ws)
    marker = os.path.join(ws, "k03_marker.txt")
    content = "k03-ok"
    if not os.path.exists(binary):
        print("RED  no %s - run cargo build --workspace --bins first" % binary)
        return False

    stub = Stub(marker, content).start()
    token = "d01b-token"
    app = smoke.App(binary, home, data, ws, stub.port, token)
    ok = True
    try:
        app.start()
        created = post_json("http://127.0.0.1:%d/api/sessions" % app.port, token, {})
        sid = created.get("id") or created.get("task_id") or (created.get("session") or {}).get("id")
        if not sid:
            print("RED  could not create a session: %s" % json.dumps(created))
            return False
        post_json("http://127.0.0.1:%d/api/chat" % app.port, token,
                  {"input": "create the marker file", "session_id": sid})
        text = wait_turn(app.port, token, sid, marker, stub)
        log = log_text(data)

        rows = [l for l in text.split(NL) if "[turn-outcome]" in l]
        settled = [l for l in log.split(NL) if "turn outcome settled" in l]
        present = os.path.exists(marker)
        got = ""
        if present:
            try:
                with open(marker, errors="replace") as fh:
                    got = fh.read()
            except Exception:
                got = ""
        result = stub.tool_results[-1] if stub.tool_results else ""
        print("- stub requests=%d stream=true=%s tool results=%d marker=%s"
              % (stub.requests, stub.saw_stream, len(stub.tool_results), present))
        if rows:
            print("   history: %s" % rows[-1].strip()[:240])
        if result:
            print("   tool result: %s" % result.replace(NL, " ")[:200])
        if settled:
            print("   log:     %s" % settled[-1].strip()[-200:])

        # 1. The degraded path is the one under test: the app DID ask for a
        #    stream and the stub answered non-SSE (it always does).
        ok &= check(stub.saw_stream,
                    "the app asked for a stream (stream=true) and got JSON back")

        # 2. The tool ACTUALLY ran: the marker is on disk with the right bytes.
        ok &= check(present and got == content,
                    "the write_file tool created the marker with its content",
                    "path=%s present=%s bytes=%r" % (marker, present, got[:40]))

        # 3. The tool result was fed BACK to the model - impossible unless the
        #    call survived the non-SSE degradation and executed.
        ok &= check(len(stub.tool_results) >= 1,
                    "the tool ran and its result reached the model (role: tool)",
                    "requests=%d" % stub.requests)

        # 4. And the result is not a refusal/failure wearing a success shape.
        low = result.lower()
        bad = [w for w in ("error", "failed", "denied", "not permitted", "refused")
               if w in low]
        ok &= check(bool(result) and not bad,
                    "the tool result is a real write, not a failure",
                    "matched=%s" % (bad or "none"))

        # 5. The turn did not settle failed in the tool stage (the K-03 symptom
        #    was a turn that reported nothing and executed nothing).
        joined = NL.join(rows)
        failed_tool = ('"terminal":"failed"' in joined) or ('"stage":"tool"' in joined and '"terminal":"failed"' in joined)
        ok &= check(bool(rows) and not failed_tool,
                    "the persisted turn outcome is not failed in the tool stage",
                    rows[-1].strip()[:200] if rows else "no [turn-outcome] row")
        ok &= check("terminal=Failed" not in NL.join(settled),
                    "no settle line says terminal=Failed")

        if out_dir:
            os.makedirs(out_dir, exist_ok=True)
            with open(os.path.join(out_dir, "d01b.json"), "w") as fh:
                json.dump({
                    "stub_requests": stub.requests,
                    "saw_stream": stub.saw_stream,
                    "marker_present": present,
                    "marker_bytes": got,
                    "tool_result": result,
                    "outcome_rows": rows,
                    "settle_lines": settled,
                    "ok": ok,
                }, fh, indent=2)
        return ok
    finally:
        stub.stop()
        app.stop()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default="/tmp/close-qa-d01b")
    ap.add_argument("--out", default="")
    ap.add_argument("--binary", default=os.path.join(REPO, "target", "debug", "close-gui"))
    args = ap.parse_args()
    os.makedirs(args.root, exist_ok=True)
    ok = run(args.root, args.binary, args.out)
    print("%s d01b" % ("OK  " if ok else "RED "))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
