"""End-to-end tests for the Close Agent Python SDK against a real close sdk process."""

import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "sdk" / "python" / "src"))

from close_sdk import (  # noqa: E402
    CloseAgent,
    CloseAgentConfig,
    CloseClient,
    CloseClientConfig,
    JsonRpcError,
)


def find_binary():
    candidates = []
    if os.environ.get("CLOSE_BIN"):
        candidates.append(Path(os.environ["CLOSE_BIN"]))
    candidates.append(ROOT / "target" / "debug" / "close")
    candidates.append(ROOT / "target" / "release" / "close")
    which = shutil.which("close")
    if which:
        candidates.append(Path(which))
    for candidate in candidates:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    raise unittest.SkipTest("close binary not built; run cargo build -p close-cli --bin close or set CLOSE_BIN")


class SdkTest(unittest.TestCase):
    def setUp(self):
        self.binary = find_binary()
        self.tmp = Path(tempfile.mkdtemp(prefix="close-py-sdk-"))
        self.home = self.tmp / "home"
        self.data = self.tmp / "data"
        self.cwd = self.tmp / "work"
        self.home.mkdir()
        self.data.mkdir()
        self.cwd.mkdir()
        self.env = {
            "CLOSE_CODE_HOME": str(self.home),
            "CLOSE_CODE_DATA_DIR": str(self.data),
            "CLOSE_CODE_KEYRING": "memory",
            "NO_COLOR": "1",
        }

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def agent(self, **overrides):
        kwargs = dict(
            provider="mock",
            model="mock-model",
            cwd=str(self.cwd),
            close_bin=self.binary,
            env=self.env,
        )
        kwargs.update(overrides)
        return CloseAgent(CloseAgentConfig(**kwargs))

    def test_initialize_and_prompt_round_trip(self):
        with self.agent() as agent:
            self.assertEqual(agent.server_info.name, "close-agent-sdk-runtime")
            self.assertTrue(agent.server_info.version)
            session = agent.start_session("py-session-1")
            result = session.run("say hello")
            self.assertIn("[Mock]", result.final_response)
            self.assertEqual(result.finish_reason, "ok")
            types = [e.get("type") for e in result.events]
            self.assertIn("assistant/message", types)
            self.assertIn("turn/finished", types)
            self.assertTrue(any(n.method == "session.status" for n in result.notifications))

    def test_slash_command_query_returns_command_execution(self):
        with self.agent() as agent:
            session = agent.start_session("py-session-cmd")
            result = session.run("/help")
            self.assertEqual(result.finish_reason, "success")
            self.assertIn("Commands:", result.final_response)

    def test_working_directory_get_and_set(self):
        sub = self.cwd / "sub"
        sub.mkdir()
        with self.agent() as agent:
            session = agent.start_session("py-session-cwd")
            self.assertEqual(Path(session.get_working_directory()).resolve(), self.cwd.resolve())
            changed = session.set_working_directory("sub")
            self.assertEqual(Path(changed).resolve(), sub.resolve())
            self.assertEqual(Path(session.get_working_directory()).resolve(), sub.resolve())
            with self.assertRaises(JsonRpcError) as ctx:
                session.set_working_directory("does-not-exist")
            self.assertEqual(ctx.exception.code, -32602)

    def test_resume_unknown_session_is_an_error(self):
        with self.agent() as agent:
            with self.assertRaises(JsonRpcError) as ctx:
                agent.resume_session("no-such-session")
            self.assertEqual(ctx.exception.code, -32602)

    def test_notifications_and_wait_stream_until_idle(self):
        with self.agent() as agent:
            sid = "py-session-stream"
            client = agent.client
            sub = client.subscribe(lambda n: n.session_id == sid)
            try:
                message_id = client.session_prompt(sid, [{"type": "text", "text": "stream me"}])
                self.assertTrue(message_id)
                client.session_wait(sid, timeout=60)
                seen = []
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    try:
                        n = sub.next(timeout=0.3)
                    except Exception:
                        break
                    seen.append(n)
                    if n.method == "session.status" and n.params.get("status") == "idle":
                        # give the reader a beat to enqueue anything right after
                        time.sleep(0.1)
                        while sub.try_next() is not None:
                            extra = sub.try_next()
                            if extra is not None:
                                seen.append(extra)
                        break
                methods = [n.method for n in seen]
                self.assertIn("session.status", methods)
                self.assertIn("session.event", methods)
                statuses = [n.params.get("status") for n in seen if n.method == "session.status"]
                self.assertIn("running", statuses)
                self.assertIn("idle", statuses)
                events = [n.params.get("event", {}).get("type") for n in seen if n.method == "session.event"]
                self.assertIn("assistant/message", events)
                self.assertIn("turn/finished", events)
            finally:
                sub.close()

    def test_invalid_content_block_is_rejected_with_invalid_params(self):
        with self.agent() as agent:
            session = agent.start_session("py-session-bad")
            with self.assertRaises(JsonRpcError) as ctx:
                session.prompt([{"type": "image", "data": "aaaa", "mimeType": "image/png"}])
            self.assertEqual(ctx.exception.code, -32602)

    def test_close_is_bounded_and_idempotent(self):
        client = CloseClient(CloseClientConfig(close_bin=self.binary, env=self.env, cwd=str(self.cwd)))
        client.start()
        client.initialize(cwd=str(self.cwd), provider="mock", model="mock-model")
        proc = client._proc
        self.assertIsNotNone(proc)
        started = time.monotonic()
        client.close()
        self.assertLess(time.monotonic() - started, 10)
        self.assertIsNone(client._proc)
        self.assertIsNotNone(proc.poll(), "runtime process must be reaped")
        client.close()  # idempotent


if __name__ == "__main__":
    unittest.main()
