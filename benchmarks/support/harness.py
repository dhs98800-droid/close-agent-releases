#!/usr/bin/env python3
"""Shared benchmark harness for Close Agent.

Every benchmark directory measures one user path and exposes

    def run(ctx) -> dict

returning at least:

    {
      "capability": bool,           # did the path do what a user needs?
      "capability_detail": str,     # one line, shown in reports and on failure
      "samples_ms": [float, ...],   # wall-clock samples in milliseconds
      "metrics": {...},             # optional numbers (rows, bytes, ...)
      "unit": "description",        # what is being timed
    }

Nothing here imports third-party packages. Synthetic inputs are generated
from fixed constants into a private temporary directory; no user database,
no real ~/.close-code and no network service is touched.
"""
from __future__ import annotations

import json
import os
import queue
import re
import shutil
import socket
import sqlite3
import statistics
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

CLOSE_HDR = "close-bench/1"


def find_binary(repo_root, explicit=None):
    """Locate the close CLI binary: --binary / env / target dirs."""
    candidates = []
    if explicit:
        candidates.append(Path(explicit))
    env_bin = os.environ.get("CLOSE_BENCH_BINARY")
    if env_bin:
        candidates.append(Path(env_bin))
    if os.environ.get("CARGO_TARGET_DIR"):
        td = Path(os.environ["CARGO_TARGET_DIR"])
        candidates += [td / "debug" / "close", td / "release" / "close"]
    candidates += [
        Path(repo_root) / "target" / "debug" / "close",
        Path(repo_root) / "target" / "release" / "close",
        # linked worktrees often share the main checkout's target directory
        Path(repo_root).parent.parent / "target" / "debug" / "close",
        Path(repo_root).parent.parent / "target" / "release" / "close",
    ]
    for c in candidates:
        if c.is_file() and os.access(str(c), os.X_OK):
            return c.resolve()
    raise FileNotFoundError(
        "close binary not found; build it with 'cargo build -p close-cli -p close-gui' or pass --binary"
    )


def percentile(samples, pct):
    if not samples:
        return 0.0
    ordered = sorted(samples)
    idx = max(0, min(len(ordered) - 1, int(round((pct / 100.0) * (len(ordered) - 1)))))
    return ordered[idx]


def summarize(samples):
    if not samples:
        return {"count": 0, "min_ms": 0.0, "median_ms": 0.0, "p95_ms": 0.0, "max_ms": 0.0}
    return {
        "count": len(samples),
        "min_ms": round(min(samples), 3),
        "median_ms": round(statistics.median(samples), 3),
        "p95_ms": round(percentile(samples, 95), 3),
        "max_ms": round(max(samples), 3),
    }


def http_request(url, headers=None, data=None, method=None, timeout=15):
    req = urllib.request.Request(url, data=data, method=method or ("POST" if data is not None else "GET"))
    for k, v in (headers or {}).items():
        req.add_header(k, v)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.status, dict(resp.headers), resp.read()


class GuiServer:
    """A real close-gui process on an ephemeral port with an isolated home."""

    def __init__(self, binary, env, extra_env=None):
        self.binary = Path(binary)
        self.proc = None
        self.port = None
        self.token = None
        e = dict(env)
        e["CLOSE_NO_BROWSER"] = "1"
        e["NO_COLOR"] = "1"
        if extra_env:
            e.update(extra_env)
        self.env = e
        self._lines = queue.Queue()
        self._start_time = None

    def start(self, timeout=20.0):
        self._start_time = time.perf_counter()
        self.proc = subprocess.Popen(
            [str(self.binary)],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
            env=self.env,
        )

        def pump():
            try:
                for line in self.proc.stdout:
                    self._lines.put(line)
            except Exception:
                pass

        threading.Thread(target=pump, daemon=True).start()
        deadline = time.time() + timeout
        buf = []
        url = None
        while time.time() < deadline:
            try:
                line = self._lines.get(timeout=0.2)
            except queue.Empty:
                if self.proc.poll() is not None:
                    break
                continue
            buf.append(line)
            m = re.search(r"http://127\.0\.0\.1:(\d+)/#token=([A-Za-z0-9_-]+)", line)
            if m:
                self.port = int(m.group(1))
                self.token = m.group(2)
                url = "http://127.0.0.1:%d" % self.port
                break
        if not url:
            self.stop()
            raise RuntimeError("close-gui did not report its URL; output: %r" % "".join(buf[-10:]))
        # wait until the HTTP listener answers /
        end = time.time() + timeout
        while time.time() < end:
            try:
                status, _, _ = http_request(url + "/", timeout=2)
                if status == 200:
                    return self
            except Exception:
                time.sleep(0.02)
        self.stop()
        raise RuntimeError("close-gui started on %s but / never returned 200" % url)

    @property
    def base_url(self):
        return "http://127.0.0.1:%d" % self.port

    def auth(self):
        return {"Authorization": "Bearer %s" % self.token}

    def stop(self):
        if self.proc is not None and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except Exception:
                self.proc.kill()
        self.proc = None

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()


class Ctx:
    def __init__(self, repo_root, binary, profile="ci", iters_override=None, keep=False):
        self.repo_root = Path(repo_root).resolve()
        self.binary = Path(binary).resolve()
        self.gui_binary = self.binary.with_name("close-gui" + (".exe" if os.name == "nt" else ""))
        self.profile = profile
        self.iters_override = iters_override
        self.keep = keep
        self.root = Path(tempfile.mkdtemp(prefix="close-bench-"))
        self.home = self.root / "home"
        self.data_dir = self.root / "data"
        self.workspace = self.root / "workspace"
        for d in (self.home, self.data_dir, self.workspace):
            d.mkdir(parents=True, exist_ok=True)
        self.env = dict(os.environ)
        self.env.update({
            "CLOSE_CODE_HOME": str(self.home),
            "CLOSE_CODE_DATA_DIR": str(self.data_dir),
            "NO_COLOR": "1",
            "CLOSE_NO_BROWSER": "1",
            "CLOSE_LANG": "en",
        })
        for k in ("COLORFGBG", "CLOSE_NO_COLOR"):
            self.env.pop(k, None)
        self._corpus = None
        self._counter = 0
        self._version = None

    def close(self):
        if not self.keep:
            shutil.rmtree(self.root, ignore_errors=True)

    # ---- sizing profiles ------------------------------------------------
    def size(self, ci, quick=None, full=None):
        if self.profile == "quick":
            return quick if quick is not None else max(1, ci // 2)
        if self.profile == "full":
            return full if full is not None else ci * 2
        return ci

    def iters(self, default=5):
        if self.iters_override is not None:
            return max(1, self.iters_override)
        if self.profile == "quick":
            return max(1, min(default, 2))
        return default

    # ---- CLI ------------------------------------------------------------
    def cli(self, args, timeout=120, input_text=None):
        return subprocess.run(
            [str(self.binary)] + [str(a) for a in args],
            capture_output=True,
            text=True,
            cwd=str(self.workspace),
            env=self.env,
            timeout=timeout,
            input=input_text,
        )

    def cli_timed(self, args, timeout=120):
        t0 = time.perf_counter()
        cp = self.cli(args, timeout=timeout)
        return cp, (time.perf_counter() - t0) * 1000.0

    def measure_cli(self, args, iters=5, warmup=1, timeout=120):
        for _ in range(warmup):
            cp = self.cli(args, timeout=timeout)
            if cp.returncode != 0:
                return [0.0], cp
        samples = []
        last = None
        for _ in range(iters):
            last, ms = self.cli_timed(args, timeout=timeout)
            samples.append(round(ms, 3))
        return samples, last

    def workspace_version(self):
        if self._version is None:
            text = (self.repo_root / "Cargo.toml").read_text(encoding="utf-8")
            m = re.search(r'\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"', text, re.M)
            self._version = m.group(1) if m else ""
        return self._version

    # ---- synthetic corpus ----------------------------------------------
    def _db(self):
        return sqlite3.connect(str(self.data_dir / "close.db"))

    def new_session(self, title):
        cp = self.cli(["session", "new", "--title", title])
        if cp.returncode != 0:
            raise RuntimeError("session new failed: %s" % (cp.stderr or cp.stdout))
        m = re.search(r"id:\s*([0-9a-fA-F-]{8,})", cp.stdout)
        if not m:
            raise RuntimeError("could not parse session id from: %r" % cp.stdout)
        return m.group(1)

    def seed_session(self, title, messages):
        """Create a session via the real CLI and append synthetic messages
        directly to the SQLite rows + FTS index the product reads."""
        sid = self.new_session(title)
        conn = self._db()
        try:
            ts = "2026-12-15T09:00:00Z"
            for i, item in enumerate(messages):
                if isinstance(item, str):
                    role, content = ("user" if i % 2 == 0 else "assistant"), item
                else:
                    role, content = item
                cur = conn.execute(
                    "INSERT INTO messages (session_id, role, content, created_at, seq) VALUES (?,?,?,?,?)",
                    (sid, role, content, ts, i + 1),
                )
                mid = cur.lastrowid
                conn.execute(
                    "INSERT INTO message_fts (content, session_id, role, ts, message_id) VALUES (?,?,?,?,?)",
                    (content, sid, role, ts, mid),
                )
            conn.commit()
        finally:
            conn.close()
        return sid

    def corpus(self, count=40):
        """A cached corpus of sessions, each with two messages."""
        if self._corpus is None:
            self._corpus = []
        while len(self._corpus) < count:
            i = len(self._corpus)
            sid = self.seed_session(
                "bench corpus session %03d" % i,
                [
                    "benchmark corpus question %03d about read_file and run_shell" % i,
                    "benchmark corpus answer %03d: inspected read_file history and ran tests" % i,
                ],
            )
            self._corpus.append(sid)
        return self._corpus[:count]

    # ---- GUI ------------------------------------------------------------
    def start_gui(self, extra_env=None):
        if not self.gui_binary.is_file():
            raise FileNotFoundError(
                "close-gui binary not found at %s; build it with 'cargo build -p close-gui'"
                % self.gui_binary
            )
        return GuiServer(self.gui_binary, self.env, extra_env=extra_env).start()

    # ---- timing helper --------------------------------------------------
    def time(self, fn, iters=5, warmup=1):
        for _ in range(warmup):
            fn()
        samples = []
        for _ in range(iters):
            t0 = time.perf_counter()
            fn()
            samples.append(round((time.perf_counter() - t0) * 1000.0, 3))
        return samples


def tiny_png():
    """A valid 1x1 transparent PNG (fixed bytes, no external fixture)."""
    import base64
    return base64.b64decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="
    )


def multipart_body(field_name, filename, content_type, data):
    boundary = "----closebenchtboundary7MA4YWxkTrZu0gW"
    head = (
        "--%s\r\n"
        'Content-Disposition: form-data; name="%s"; filename="%s"\r\n'
        "Content-Type: %s\r\n\r\n" % (boundary, field_name, filename, content_type)
    ).encode("utf-8")
    tail = ("\r\n--%s--\r\n" % boundary).encode("utf-8")
    return head + data + tail, "multipart/form-data; boundary=%s" % boundary
