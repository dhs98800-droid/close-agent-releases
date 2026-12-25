"""Low-level JSON-RPC 2.0 client for the Close Agent SDK runtime (close sdk).

Newline-delimited JSON-RPC over the child process's stdio, aligned with the
Agent SDK client contract: the client owns the subprocess, performs
the initialize handshake, fans notifications out to subscriptions, answers
server-to-client requests (approval/request, user-question/ask) through
callbacks, and tears the child down through a bounded shutdown ladder.
"""

from __future__ import annotations

import json
import os
import queue
import subprocess
import threading
import time
import uuid
from collections import deque
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Tuple

from .errors import (
    JsonRpcError,
    RequestTimeoutError,
    SdkProtocolError,
    TransportClosedError,
)
from .models import InitializeResult, JsonObject, Notification, content_blocks

NotificationFilter = Callable[[Notification], bool]
ApprovalHandler = Callable[[JsonObject], str]
UserQuestionHandler = Callable[[JsonObject, threading.Event], JsonObject]


@dataclass
class CloseClientConfig:
    """Configuration for launching the local Close SDK runtime."""

    close_bin: Optional[str] = None
    cwd: Optional[str] = None
    env: Dict[str, str] = field(default_factory=dict)
    initialize_timeout_seconds: float = 30.0
    request_timeout_seconds: Optional[float] = None
    shutdown_timeout_seconds: float = 2.0
    on_approval_request: Optional[ApprovalHandler] = None
    on_user_question: Optional[UserQuestionHandler] = None


class NotificationSubscription:
    """One client-side notification stream, async-iterable and drainable."""

    def __init__(self, client: "CloseClient", subscriber_id: int, filter_fn: Optional[NotificationFilter]):
        self._client = client
        self._id = subscriber_id
        self._filter = filter_fn
        self._queue: "queue.Queue[Any]" = queue.Queue()
        self._failure: Optional[BaseException] = None
        self._closed = False

    def push(self, notification: Notification) -> None:
        if self._closed:
            return
        try:
            matches = self._filter is None or bool(self._filter(notification))
        except BaseException as exc:  # a throwing filter fails only this subscription
            self.fail(exc)
            self.close()
            return
        if matches:
            self._queue.put(notification)

    def fail(self, error: BaseException) -> None:
        if self._failure is None:
            self._failure = error
            self._queue.put(error)

    def next(self, timeout: Optional[float] = None) -> Notification:
        try:
            item = self._queue.get(timeout=timeout)
        except queue.Empty:
            raise RequestTimeoutError("timed out waiting for a notification")
        if isinstance(item, BaseException):
            raise item
        return item

    def try_next(self) -> Optional[Notification]:
        try:
            item = self._queue.get_nowait()
        except queue.Empty:
            return None
        if isinstance(item, BaseException):
            raise item
        return item

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        self._client._unsubscribe(self._id)
        while True:
            try:
                self._queue.get_nowait()
            except queue.Empty:
                break
        self.fail(TransportClosedError("notification subscription closed"))

    def __iter__(self):
        while True:
            yield self.next()


class CloseClient:
    """Synchronous JSON-RPC client for the Close Agent SDK runtime over stdio."""

    def __init__(self, config: Optional[CloseClientConfig] = None, *, _launch_args: Optional[List[str]] = None):
        self.config = config or CloseClientConfig()
        self._launch_args = _launch_args
        self._proc: Optional[subprocess.Popen] = None
        self._write_lock = threading.Lock()
        self._pending: Dict[str, "queue.Queue[Any]"] = {}
        self._pending_lock = threading.Lock()
        self._early: Dict[str, Any] = {}
        self._subscribers: Dict[int, NotificationSubscription] = {}
        self._subscriber_seq = 0
        self._subscriber_lock = threading.Lock()
        self._stderr_lines: deque = deque(maxlen=400)
        self._reader: Optional[threading.Thread] = None
        self._stderr_thread: Optional[threading.Thread] = None
        self._request_tasks: Dict[str, threading.Event] = {}
        self._closing = False
        self._failure: Optional[BaseException] = None

    # -- lifecycle -----------------------------------------------------
    def __enter__(self) -> "CloseClient":
        self.start()
        return self

    def __exit__(self, _exc_type, _exc, _tb) -> None:
        self.close()

    def _default_launch_args(self) -> List[str]:
        binary = (
            self.config.close_bin
            or os.environ.get("CLOSE_BIN")
            or "close"
        )
        return [binary, "sdk"]

    def start(self) -> None:
        if self._proc is not None:
            return
        env = os.environ.copy()
        env.update(self.config.env)
        args = list(self._launch_args or self._default_launch_args())
        cwd = str(Path(self.config.cwd).resolve()) if self.config.cwd else None
        self._proc = subprocess.Popen(
            args,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            cwd=cwd,
            env=env,
            bufsize=1,
        )
        self._failure = None
        self._reader = threading.Thread(target=self._read_loop, name="close-sdk-reader", daemon=True)
        self._reader.start()
        self._stderr_thread = threading.Thread(target=self._stderr_loop, name="close-sdk-stderr", daemon=True)
        self._stderr_thread.start()

    def close(self) -> None:
        """Close the runtime after a bounded opportunity to flush state."""
        with self._subscriber_lock:
            self._closing = True
            tasks = list(self._request_tasks.values())
            for ev in tasks:
                ev.set()
        proc = self._proc
        if proc is None:
            return
        shutdown_ok = False
        try:
            self.request("shutdown", {}, timeout=self.config.shutdown_timeout_seconds)
            shutdown_ok = True
        except Exception as exc:
            self._stderr_lines.append(f"shutdown request failed: {exc}")
        try:
            if proc.stdin:
                proc.stdin.close()
        except Exception:
            pass
        if shutdown_ok:
            try:
                proc.wait(timeout=self.config.shutdown_timeout_seconds)
            except subprocess.TimeoutExpired:
                pass
        if proc.poll() is None:
            try:
                proc.terminate()
            except ProcessLookupError:
                pass
        if proc.poll() is None:
            try:
                proc.wait(timeout=self.config.shutdown_timeout_seconds)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        for stream in (proc.stdout, proc.stderr):
            try:
                if stream is not None:
                    stream.close()
            except Exception:
                pass
        if self._reader is not None and self._reader.is_alive() and self._reader is not threading.current_thread():
            self._reader.join(timeout=0.5)
        if self._stderr_thread is not None and self._stderr_thread.is_alive() and self._stderr_thread is not threading.current_thread():
            self._stderr_thread.join(timeout=0.5)
        self._proc = None
        self._fail_all(TransportClosedError("Close SDK runtime closed"))
        for sub in list(self._subscribers.values()):
            sub.fail(TransportClosedError("Close SDK runtime closed"))

    def _runtime_diagnostics(self) -> str:
        tail = "\n".join(self._stderr_lines)
        return f"stderr tail:\n{tail}" if tail else ""

    # -- transport -----------------------------------------------------
    def _stderr_loop(self) -> None:
        proc = self._proc
        if proc is None or proc.stderr is None:
            return
        try:
            for line in proc.stderr:
                self._stderr_lines.append(line.rstrip("\n"))
        except Exception:
            pass

    def _read_loop(self) -> None:
        proc = self._proc
        if proc is None or proc.stdout is None:
            return
        try:
            for line in proc.stdout:
                line = line.strip()
                if not line:
                    continue
                self._handle_line(line)
        except Exception as exc:
            self._fall(exc)
        finally:
            if not self._closing:
                self._fall(TransportClosedError("Close SDK runtime closed stdout"))
            else:
                self._fail_all(TransportClosedError("Close SDK runtime closed"))
            for sub in list(self._subscribers.values()):
                sub.fail(TransportClosedError("Close SDK runtime stream ended"))

    def _fall(self, error: BaseException) -> None:
        if self._failure is None:
            self._failure = error
        self._fail_all(self._failure)
        for sub in list(self._subscribers.values()):
            sub.fail(self._failure)

    def _fail_all(self, error: BaseException) -> None:
        with self._pending_lock:
            pending = list(self._pending.values())
            self._pending.clear()
        for q in pending:
            q.put(error)

    def _write(self, frame: JsonObject) -> None:
        proc = self._proc
        if proc is None or proc.stdin is None:
            raise TransportClosedError("Close SDK runtime is not started")
        data = json.dumps(frame, ensure_ascii=False) + "\n"
        with self._write_lock:
            try:
                proc.stdin.write(data)
                proc.stdin.flush()
            except Exception as exc:
                raise TransportClosedError(f"could not write to runtime: {exc}") from exc

    def _handle_line(self, line: str) -> None:
        try:
            frame = json.loads(line)
        except Exception:
            return
        if not isinstance(frame, dict):
            return
        if "method" in frame and ("id" in frame):
            self._handle_runtime_request(frame)
            return
        if "method" in frame:
            notif = Notification.from_frame(frame)
            with self._subscriber_lock:
                subs = list(self._subscribers.values())
            for sub in subs:
                sub.push(notif)
            return
        if "id" in frame:
            key = json.dumps(frame["id"], separators=(",", ":"))
            with self._pending_lock:
                q = self._pending.pop(key, None)
            if q is None:
                with self._pending_lock:
                    self._early[key] = frame
                return
            if "error" in frame and isinstance(frame["error"], dict):
                err = frame["error"]
                q.put(JsonRpcError(err.get("code"), str(err.get("message") or "JSON-RPC error"), err.get("data")))
            else:
                q.put(frame.get("result"))

    def _handle_runtime_request(self, frame: JsonObject) -> None:
        req_id = frame.get("id")
        method = frame.get("method")
        params = frame.get("params") if isinstance(frame.get("params"), dict) else {}

        def respond(result: Any = None, error: Optional[JsonObject] = None) -> None:
            try:
                if error is not None:
                    self._write({"jsonrpc": "2.0", "id": req_id, "error": error})
                else:
                    self._write({"jsonrpc": "2.0", "id": req_id, "result": result})
            except Exception:
                pass

        if method == "approval/request":
            handler = self.config.on_approval_request
            if handler is None:
                respond(result={"outcome": "rejected"})
                return
            try:
                outcome = handler(params)
            except Exception:
                outcome = "rejected"
            if outcome not in ("allowed-once", "rejected", "cancelled"):
                outcome = "rejected"
            respond(result={"outcome": outcome})
            return
        if method == "user-question/ask":
            handler = self.config.on_user_question
            if handler is None:
                respond(result={"cancelled": True})
                return
            cancel_event = threading.Event()
            request_id = str(params.get("requestId") or req_id)
            self._request_tasks[request_id] = cancel_event

            def run_question() -> None:
                try:
                    answer = handler(params, cancel_event)
                except Exception:
                    answer = {"cancelled": True}
                self._request_tasks.pop(request_id, None)
                respond(result=answer)

            threading.Thread(target=run_question, name="close-sdk-question", daemon=True).start()
            return
        respond(error={"code": -32601, "message": f"method not found: {method}"})

    # -- protocol requests --------------------------------------------
    def request(self, method: str, params: Optional[JsonObject], timeout: Optional[float] = None):
        if self._proc is None:
            raise TransportClosedError("Close SDK runtime is not started")
        if self._failure is not None:
            raise self._failure
        req_id = "req_" + uuid.uuid4().hex
        key = json.dumps(req_id, separators=(",", ":"))
        q: "queue.Queue[Any]" = queue.Queue()
        with self._pending_lock:
            early = self._early.pop(key, None)
            if early is None:
                self._pending[key] = q
        frame = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            frame["params"] = params
        if early is None:
            self._write(frame)
        wait_timeout = timeout if timeout is not None else self.config.request_timeout_seconds
        try:
            item = q.get(timeout=wait_timeout) if early is None else _frame_result(early)
        except queue.Empty:
            with self._pending_lock:
                self._pending.pop(key, None)
            raise RequestTimeoutError(f"{method} timed out")
        if isinstance(item, BaseException):
            raise item
        return item

    def notify(self, method: str, params: Optional[JsonObject] = None) -> None:
        frame = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            frame["params"] = params
        self._write(frame)

    # -- subscriptions -------------------------------------------------
    def subscribe(self, filter_fn: Optional[NotificationFilter] = None) -> NotificationSubscription:
        with self._subscriber_lock:
            self._subscriber_seq += 1
            sid = self._subscriber_seq
            sub = NotificationSubscription(self, sid, filter_fn)
            self._subscribers[sid] = sub
            return sub

    def _unsubscribe(self, subscriber_id: int) -> None:
        with self._subscriber_lock:
            self._subscribers.pop(subscriber_id, None)

    # -- high level protocol methods ----------------------------------
    def initialize(
        self,
        *,
        cwd: str,
        provider: str = "mock",
        model: str = "mock-model",
        reasoning_effort: Optional[str] = None,
        max_tokens: Optional[int] = None,
        approval_requests: bool = False,
        user_questions: bool = False,
    ) -> InitializeResult:
        payload: JsonObject = {
            "cwd": str(Path(cwd).resolve()),
            "provider": provider,
            "model": model,
        }
        if reasoning_effort is not None:
            payload["reasoningEffort"] = reasoning_effort
        if max_tokens is not None:
            payload["maxTokens"] = max_tokens
        if approval_requests:
            payload["approvalRequests"] = True
        if user_questions:
            payload["capabilities"] = {"userQuestions": True}
        try:
            raw = self.request("initialize", payload, timeout=self.config.initialize_timeout_seconds)
        except Exception as exc:
            diagnostics = self._runtime_diagnostics()
            if diagnostics and isinstance(exc, (JsonRpcError, TransportClosedError, RequestTimeoutError)):
                raise type(exc)(f"{exc}\n{diagnostics}") if not isinstance(exc, JsonRpcError) else JsonRpcError(
                    exc.code, f"{exc.message}\n{diagnostics}", exc.data
                )
            raise
        return InitializeResult.from_json(raw or {})

    def session_prompt(self, session_id: str, blocks: List[JsonObject], *, time_zone: Optional[str] = None) -> str:
        payload: JsonObject = {"sessionId": session_id, "contentBlocks": blocks}
        if time_zone is not None:
            payload["timeZone"] = time_zone
        result = self.request("session/prompt", payload)
        if not isinstance(result, dict) or not isinstance(result.get("messageId"), str):
            raise SdkProtocolError("session/prompt response is missing messageId")
        return result["messageId"]

    def session_query(self, session_id: str, blocks: List[JsonObject]) -> JsonObject:
        result = self.request("session/query", {"sessionId": session_id, "contentBlocks": blocks})
        if not isinstance(result, dict) or result.get("kind") not in ("prompt", "command"):
            raise SdkProtocolError("session/query response has an unknown kind")
        return result

    def session_resume(self, session_id: str, permission_mode: Optional[str] = None) -> None:
        payload: JsonObject = {"sessionId": session_id}
        if permission_mode is not None:
            payload["permissionMode"] = permission_mode
        self.request("session/resume", payload)

    def session_wait(self, session_id: str, timeout: Optional[float] = None) -> None:
        self.request("session/wait", {"sessionId": session_id}, timeout=timeout)

    def get_working_directory(self, session_id: str) -> str:
        result = self.request("session/working-directory/get", {"sessionId": session_id})
        if not isinstance(result, dict) or not isinstance(result.get("cwd"), str):
            raise SdkProtocolError("working-directory/get response is missing cwd")
        return result["cwd"]

    def set_working_directory(self, session_id: str, path: str) -> str:
        result = self.request("session/working-directory/set", {"sessionId": session_id, "path": path})
        if not isinstance(result, dict) or not isinstance(result.get("cwd"), str):
            raise SdkProtocolError("working-directory/set response is missing cwd")
        return result["cwd"]

    def shutdown(self) -> None:
        self.request("shutdown", {}, timeout=self.config.shutdown_timeout_seconds)


def _frame_result(frame: JsonObject):
    if "error" in frame and isinstance(frame["error"], dict):
        err = frame["error"]
        raise JsonRpcError(err.get("code"), str(err.get("message") or "JSON-RPC error"), err.get("data"))
    return frame.get("result")
