#!/usr/bin/env python3
"""A scripted, OpenAI-compatible model endpoint for the end-to-end scenario bench.

Why this exists
---------------
This bench measures the AGENT -- the tool loop, patch application, journal,
session store, concurrency handling and crash recovery -- not the intelligence
of one particular model. On a machine with no reachable model endpoint (every
profile in the real config has an empty key, and no local server is listening),
a deterministic scripted server is the only way to keep the measurement
reproducible: a failure then points at product code instead of at model luck.

What it speaks
--------------
Just enough of the OpenAI wire for the REAL client (close-core's
openai_provider.rs), so the real request builder, SSE parser, tool-call
accumulator, usage accounting and error paths all run unchanged:

    POST /v1/chat/completions   (SSE when "stream": true, JSON otherwise)
    GET  /v1/models

How a run is scripted
---------------------
The plan is chosen by the request's "model" field; the orchestrator sets it to
"stub-<scenario>" through the profile's model id. A plan is a list of steps and
a step is selected by how many assistant messages the request already carries
("at": [n, ...]), so this server keeps NO per-conversation state: two
concurrent runs cannot interfere and a restarted run resumes at the same step.

A step is one of:
    {"at": [0], "tool": "read_file", "args": {"path": "src/lib.rs"}}
    {"at": [1], "tool_calls": [{"name": ..., "args": ...}, ...]}
    {"at": [2], "when_last_tool": "StaleContentError", "tool": "read_file", ...}
    {"at": [3], "final": "done [DONE]"}
    {"at": [4], "hang_ms": 60000}          # never answers: lets the harness kill
    {"delay_ms": 1500}                      # think time before answering

Selection rule: among the steps whose "at" contains the assistant count, the
first whose optional "when_last_tool" regex matches the LAST tool message wins;
when none matches, the first unconditional step at that position wins. A
position with no step falls back to the plan's last "final", so a runaway plan
still terminates instead of hanging the engine.

Usage numbers are derived from characters (len/4) and are therefore STUB-
REPORTED: they prove the engine sums what the provider reports across a turn,
they are not a bill.
"""

import json
import os
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PLAN_DIR = os.environ.get("STUB_PLANS", "")
LOG_PATH = os.environ.get("STUB_LOG", "")

_lock = threading.Lock()


def log(rec):
    if not LOG_PATH:
        return
    rec = dict(rec)
    rec["ts"] = round(time.time(), 3)
    line = json.dumps(rec, ensure_ascii=False)
    with _lock:
        with open(LOG_PATH, "a", encoding="utf-8") as f:
            f.write(line + "\n")


def load_plan(model):
    """Read <PLAN_DIR>/<model>.json. Missing plan is a hard error: a silently
    empty plan would look like a model that answers nothing, not like a broken
    harness."""
    path = os.path.join(PLAN_DIR, model + ".json")
    with open(path, "r", encoding="utf-8") as f:
        return json.load(f)


def last_tool_text(messages):
    for m in reversed(messages):
        if m.get("role") == "tool":
            c = m.get("content")
            if isinstance(c, str):
                return c
            if isinstance(c, list):
                return "".join(p.get("text", "") for p in c if isinstance(p, dict))
            return ""
    return ""


def assistant_count(messages):
    return sum(1 for m in messages if m.get("role") == "assistant")


def choose_step(plan, idx, last_tool):
    cands = [s for s in plan if idx in s.get("at", [])]
    fallback = None
    for s in cands:
        cond = s.get("when_last_tool")
        if cond is None:
            if fallback is None:
                fallback = s
            continue
        try:
            if re.search(cond, last_tool or "", re.S):
                return s
        except re.error:
            continue
    if fallback is not None:
        return fallback
    finals = [s for s in plan if "final" in s]
    return finals[-1] if finals else {"final": "(no step scripted) [DONE]"}


def sse(obj):
    return ("data: " + json.dumps(obj, ensure_ascii=False) + "\n\n").encode("utf-8")


def approx_tokens(text):
    return max(1, len(text) // 4)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # keep the bench output readable
        pass

    def do_GET(self):
        if self.path.rstrip("/").endswith("/v1/models"):
            body = json.dumps(
                {"object": "list", "data": [{"id": "stub", "object": "model"}]}
            ).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(404)
        self.send_header("content-length", "0")
        self.end_headers()

    def do_POST(self):
        n = int(self.headers.get("content-length", "0") or 0)
        raw = self.rfile.read(n) if n else b"{}"
        try:
            req = json.loads(raw.decode("utf-8"))
        except Exception as e:  # noqa: BLE001 - surfaced to the caller
            self.send_response(400)
            self.send_header("content-length", "0")
            self.end_headers()
            log({"error": "bad json: %s" % e})
            return

        model = req.get("model") or "stub"
        messages = req.get("messages") or []
        idx = assistant_count(messages)
        lt = last_tool_text(messages)
        try:
            plan = load_plan(model)["plan"]
        except Exception as e:  # noqa: BLE001
            self.send_response(500)
            self.send_header("content-length", "0")
            self.end_headers()
            log({"model": model, "error": "plan load failed: %s" % e})
            return

        step = choose_step(plan, idx, lt)
        delay = step.get("delay_ms", 0) / 1000.0
        if delay:
            time.sleep(delay)
        hang = step.get("hang_ms", 0) / 1000.0
        if hang:
            # The harness kills the process here: this is the "model is still
            # thinking" window, which is where a real interrupt lands.
            log({"model": model, "idx": idx, "hang_ms": step.get("hang_ms")})
            time.sleep(hang)
            return

        calls = step.get("tool_calls")
        if calls is None and step.get("tool"):
            calls = [{"name": step["tool"], "args": step.get("args", {})}]
        final = step.get("final")
        if final is None and not calls:
            final = "(empty step) [DONE]"

        rendered = ""
        if calls:
            rendered = json.dumps(calls)
        elif final:
            rendered = final
        prompt_tokens = approx_tokens(
            "".join(
                (m.get("content") if isinstance(m.get("content"), str) else "")
                or ""
                for m in messages
            )
        )
        completion_tokens = approx_tokens(rendered)

        log(
            {
                "model": model,
                "idx": idx,
                "step": calls[0]["name"] if calls else "final",
                "last_tool_head": (lt or "")[:120].replace("\n", " "),
                "prompt_tokens": prompt_tokens,
                "completion_tokens": completion_tokens,
            }
        )

        if req.get("stream"):
            self.stream_response(calls, final, prompt_tokens, completion_tokens)
        else:
            self.json_response(calls, final, prompt_tokens, completion_tokens)

    def stream_response(self, calls, final, pt, ct):
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("cache-control", "no-cache")
        self.send_header("connection", "close")
        self.end_headers()
        out = []
        out.append(sse({"choices": [{"delta": {"role": "assistant"}}]}))
        if calls:
            for i, c in enumerate(calls):
                out.append(
                    sse(
                        {
                            "choices": [
                                {
                                    "delta": {
                                        "tool_calls": [
                                            {
                                                "index": i,
                                                "id": "call_%d_%d" % (int(time.time() * 1000), i),
                                                "type": "function",
                                                "function": {
                                                    "name": c["name"],
                                                    "arguments": json.dumps(c.get("args", {})),
                                                },
                                            }
                                        ]
                                    }
                                }
                            ]
                        }
                    )
                )
            out.append(sse({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}))
        else:
            # Chunk the prose so the client's incremental text path is exercised.
            text = final or ""
            for i in range(0, len(text), 64):
                out.append(sse({"choices": [{"delta": {"content": text[i : i + 64]}}]}))
            out.append(sse({"choices": [{"delta": {}, "finish_reason": "stop"}]}))
        out.append(
            sse(
                {
                    "choices": [],
                    "usage": {
                        "prompt_tokens": pt,
                        "completion_tokens": ct,
                        "total_tokens": pt + ct,
                    },
                }
            )
        )
        out.append(b"data: [DONE]\n\n")
        try:
            for chunk in out:
                self.wfile.write(chunk)
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            # The harness killed the client mid-stream -- expected for the
            # interrupt / kill scenarios.
            pass
        self.close_connection = True

    def json_response(self, calls, final, pt, ct):
        message = {"role": "assistant", "content": final if not calls else ""}
        if calls:
            message["tool_calls"] = [
                {
                    "id": "call_%d_%d" % (int(time.time() * 1000), i),
                    "type": "function",
                    "function": {"name": c["name"], "arguments": json.dumps(c.get("args", {}))},
                }
                for i, c in enumerate(calls)
            ]
        body = json.dumps(
            {
                "id": "chatcmpl-stub",
                "object": "chat.completion",
                "choices": [
                    {
                        "index": 0,
                        "message": message,
                        "finish_reason": "tool_calls" if calls else "stop",
                    }
                ],
                "usage": {
                    "prompt_tokens": pt,
                    "completion_tokens": ct,
                    "total_tokens": pt + ct,
                },
            }
        ).encode("utf-8")
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def main():
    port = int(os.environ.get("STUB_PORT", "0"))
    srv = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    srv.daemon_threads = True
    port_file = os.environ.get("STUB_PORT_FILE", "")
    if port_file:
        with open(port_file, "w", encoding="utf-8") as f:
            f.write(str(srv.server_address[1]))
    print("stub model listening on 127.0.0.1:%d" % srv.server_address[1], flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
