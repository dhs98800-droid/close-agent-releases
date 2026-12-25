#!/usr/bin/env python3
"""A scripted OpenAI-compatible endpoint for the v3.0.6 strategy probe.

It always answers with the SAME tool call (read_file on a path that does not
exist) plus a short paragraph of text. The text matters: with no visible output
the loop's no-progress guard would close the turn on its own and hide the
mechanism under test.

Nothing here talks to a real model: the point is to drive a REAL turn of
close-agent and record what the loop does with a model that keeps hitting the
same wall.
"""
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1])
LOG = sys.argv[2]
MISSING = sys.argv[3]
STATE = {"n": 0}


def chunk(base, delta, finish=None):
    return b"data: " + json.dumps({
        **base,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    }).encode() + b"\n\n"


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_args):
        pass

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length)
        try:
            body = json.loads(raw)
        except Exception:
            body = {}
        STATE["n"] += 1
        n = STATE["n"]
        with open(LOG, "a", encoding="utf-8") as f:
            f.write(json.dumps({"n": n, "path": self.path, "body": body},
                               ensure_ascii=False) + "\n")

        content = ("Attempt %d: the file is still missing, so I will read the very "
                   "same path again; repeating the call should eventually work." % n)
        arguments = json.dumps({"path": MISSING})
        model = body.get("model", "fake")

        if body.get("stream"):
            base = {"id": "chatcmpl-%d" % n, "object": "chat.completion.chunk",
                    "created": 0, "model": model}
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(chunk(base, {"role": "assistant", "content": content}))
            self.wfile.write(chunk(base, {"tool_calls": [{
                "index": 0,
                "id": "call_%d" % n,
                "type": "function",
                "function": {"name": "read_file", "arguments": arguments},
            }]}))
            self.wfile.write(chunk(base, {}, "tool_calls"))
            self.wfile.write(b"data: [DONE]\n\n")
            return

        data = json.dumps({
            "id": "chatcmpl-%d" % n,
            "object": "chat.completion",
            "created": 0,
            "model": model,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": content,
                    "tool_calls": [{
                        "id": "call_%d" % n,
                        "type": "function",
                        "function": {"name": "read_file", "arguments": arguments},
                    }],
                },
                "finish_reason": "tool_calls",
            }],
            "usage": {"prompt_tokens": 100, "completion_tokens": 10, "total_tokens": 110},
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
