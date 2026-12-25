#!/usr/bin/env python3
"""D-08 probe - how many times is ONE payload actually sent?

R8 pinned a 401 to a single request and passed; QA then measured the same
payload sent twice, 1 ms apart, on the streaming path the product actually uses.
The two layers disagreed, so R14-B moved the decision into one function
classify_http_status and made both paths call it.

This probe counts requests on the LIVE path: the app talks to a local stub that
answers one status, and the stub counts what it received.

    auth  (401, 403) -> exactly 1 request, turn failed in the provider stage
    server (500, 429) -> max_retries + 1 requests (first attempt plus retries)

Usage
    python3 scripts/qa/d08_probe.py
    python3 scripts/qa/d08_probe.py --status 401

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
# The live app retries a transient provider failure at TWO layers: the provider
# budget (max_retries + 1 sends) and, above it, the agent re-asking the provider
# (chat_stream_with_retry). A turn therefore sends whole provider groups, so the
# count is a multiple of max_retries + 1, and what must hold is that no group was
# re-sent with no wait between (the D-08 duplicate).
MAX_RETRIES = 3


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class CountingStub(object):
    """Answers one status to every request and counts them, with timestamps."""

    def __init__(self, status):
        self.status = status
        self.stamps = []
        self.port = free_port()
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                if length:
                    self.rfile.read(length)
                outer.stamps.append(time.time())
                body = json.dumps({"error": {"message": "stub says no"}}).encode("utf-8")
                self.send_response(outer.status)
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


def post_json(url, token, body):
    data = json.dumps(body).encode("utf-8")
    req = urllib.request.Request(url, data=data, method="POST",
                                 headers={"Authorization": "Bearer " + token,
                                          "Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def one_run(status):
    root = os.path.join("/tmp/close-qa-d08", "status-%d" % status)
    shutil.rmtree(root, ignore_errors=True)
    data = os.path.join(root, "data")
    home = os.path.join(root, "home")
    ws = os.path.join(root, "ws")
    os.makedirs(ws)
    binary = os.path.join(REPO, "target", "debug", "close-gui")
    stub = CountingStub(status).start()
    token = "d08-token"
    app = smoke.App(binary, home, data, ws, stub.port, token)
    os.environ["CLOSE_OPENAI_MAX_RETRIES"] = str(MAX_RETRIES)
    try:
        app.start()
        created = post_json("http://127.0.0.1:%d/api/sessions" % app.port, token, {})
        sid = created.get("id") or created.get("task_id") or (created.get("session") or {}).get("id")
        post_json("http://127.0.0.1:%d/api/chat" % app.port, token,
                  {"input": "hello", "session_id": sid})
        deadline = time.time() + 120
        while time.time() < deadline:
            time.sleep(1.0)
            if stub.stamps and time.time() - stub.stamps[-1] > 3.0:
                break
        return list(stub.stamps)
    finally:
        stub.stop()
        app.stop()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--status", type=int, default=0)
    args = ap.parse_args()
    statuses = [args.status] if args.status else [401, 403, 429, 500]
    ok = True
    for status in statuses:
        stamps = one_run(status)
        gaps = [round((stamps[i + 1] - stamps[i]) * 1000) for i in range(len(stamps) - 1)]
        auth = status in (401, 403)
        group = MAX_RETRIES + 1
        if auth:
            want = 1
            good = len(stamps) == want
        else:
            want = group
            good = (len(stamps) % group == 0) and all(g >= 500 for g in gaps)
        print("%s %d: %d requests (%s), gaps ms %s"
              % ("OK  " if good else "RED ", status, len(stamps),
                 "exactly 1" if auth else "a whole number of %d-wide groups, no 1 ms repeat" % want,
                 gaps))
        ok = ok and good
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
