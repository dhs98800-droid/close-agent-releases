"""High-level Close Agent SDK: run turns, resume sessions, wait for completion."""

from __future__ import annotations

import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional

from .client import CloseClient, CloseClientConfig, NotificationSubscription
from .errors import JsonRpcError, SdkProtocolError
from .models import (
    JsonObject,
    Notification,
    block_text,
    content_blocks,
)


@dataclass
class CloseAgentConfig:
    """Configuration for launching and driving the local Close SDK runtime."""

    provider: str = "mock"
    model: str = "mock-model"
    reasoning_effort: Optional[str] = None
    max_tokens: Optional[int] = None
    cwd: Optional[str] = None
    runtime_cwd: Optional[str] = None
    close_bin: Optional[str] = None
    env: Dict[str, str] = field(default_factory=dict)
    initialize_timeout_seconds: float = 30.0
    request_timeout_seconds: Optional[float] = None
    shutdown_timeout_seconds: float = 2.0
    approval_requests: bool = False
    user_questions: bool = False
    on_approval_request: Optional[Callable[[JsonObject], str]] = None
    on_user_question: Optional[Callable[[JsonObject, Any], JsonObject]] = None


@dataclass
class RunResult:
    session_id: str
    final_response: str
    finish_reason: Optional[str]
    events: List[JsonObject]
    notifications: List[Notification]


class CloseAgent:
    """Reusable synchronous SDK owning one close sdk runtime subprocess."""

    def __init__(self, config: Optional[CloseAgentConfig] = None, **kwargs: Any):
        if config is not None and kwargs:
            raise TypeError("pass either CloseAgentConfig or keyword options, not both")
        self.config = config or CloseAgentConfig(**kwargs)
        cwd = str(Path(self.config.cwd or Path.cwd()).resolve())
        runtime_cwd = (
            str(Path(self.config.runtime_cwd).resolve())
            if self.config.runtime_cwd is not None
            else cwd
        )
        self._cwd = cwd
        self._client = CloseClient(
            CloseClientConfig(
                close_bin=self.config.close_bin,
                cwd=runtime_cwd,
                env=dict(self.config.env),
                initialize_timeout_seconds=self.config.initialize_timeout_seconds,
                request_timeout_seconds=self.config.request_timeout_seconds,
                shutdown_timeout_seconds=self.config.shutdown_timeout_seconds,
                on_approval_request=self.config.on_approval_request,
                on_user_question=self.config.on_user_question,
            )
        )
        self._initialized = False
        self.server_info = None

    def __enter__(self) -> "CloseAgent":
        self.start()
        return self

    def __exit__(self, _exc_type, _exc, _tb) -> None:
        self.close()

    @property
    def client(self) -> CloseClient:
        return self._client

    def start(self) -> None:
        if self._initialized:
            return
        self._client.start()
        try:
            init = self._client.initialize(
                cwd=self._cwd,
                provider=self.config.provider,
                model=self.config.model,
                reasoning_effort=self.config.reasoning_effort,
                max_tokens=self.config.max_tokens,
                approval_requests=self.config.approval_requests,
                user_questions=self.config.user_questions,
            )
        except BaseException:
            self._client.close()
            raise
        self.server_info = init.server_info
        self._initialized = True

    def close(self) -> None:
        self._client.close()
        self._initialized = False

    def start_session(self, session_id: Optional[str] = None) -> "Session":
        self.start()
        return Session(self, session_id or f"session-{uuid.uuid4().hex}")

    def resume_session(self, session_id: str) -> "Session":
        self.start()
        self._client.session_resume(session_id)
        return Session(self, session_id)

    def run(
        self,
        input_value: Any,
        *,
        session_id: Optional[str] = None,
        on_notification: Optional[Callable[[Notification], None]] = None,
        time_zone: Optional[str] = None,
    ) -> RunResult:
        return self.start_session(session_id).run(
            input_value, on_notification=on_notification, time_zone=time_zone
        )


class Session:
    """One SDK session id bound to its owning CloseAgent."""

    def __init__(self, agent: CloseAgent, session_id: str):
        self.agent = agent
        self.id = session_id

    def get_working_directory(self) -> str:
        self.agent.start()
        return self.agent.client.get_working_directory(self.id)

    def set_working_directory(self, path: str) -> str:
        self.agent.start()
        return self.agent.client.set_working_directory(self.id, path)

    def wait(self, timeout: Optional[float] = None) -> None:
        self.agent.start()
        self.agent.client.session_wait(self.id, timeout=timeout)

    def prompt(self, input_value: Any, *, time_zone: Optional[str] = None) -> str:
        self.agent.start()
        return self.agent.client.session_prompt(
            self.id, content_blocks(input_value), time_zone=time_zone
        )

    def query(self, input_value: Any) -> JsonObject:
        self.agent.start()
        return self.agent.client.session_query(self.id, content_blocks(input_value))

    def run(
        self,
        input_value: Any,
        *,
        on_notification: Optional[Callable[[Notification], None]] = None,
        time_zone: Optional[str] = None,
        command_timeout_seconds: float = 300.0,
    ) -> RunResult:
        """Run one input to completion and return its RunResult.

        Accepts either an ordinary prompt or a slash command (session/query).
        Collects session.event notifications for this session until the turn
        finishes (turn/finished event or session.status idle).
        """
        self.agent.start()
        text = block_text(input_value)
        events: List[JsonObject] = []
        notifications: List[Notification] = []
        done = {"value": False, "finish": None, "response": "", "kind": "prompt"}

        def matches(n: Notification) -> bool:
            if n.session_id != self.id:
                return False
            if n.method == "session.status":
                return True
            if n.method in ("session.event", "session.query.completed"):
                return True
            return False

        sub = self.agent.client.subscribe(matches)
        try:
            if text.lstrip().startswith("/") and "\n" not in text.strip():
                result = self.agent.client.session_query(self.id, content_blocks(input_value))
                done["kind"] = result.get("kind")
                if result.get("kind") == "command":
                    execution = result.get("execution") or {}
                    res = execution.get("result") or {}
                    out_text = str(res.get("text") or "")
                    return RunResult(
                        session_id=self.id,
                        final_response=out_text,
                        finish_reason=res.get("kind"),
                        events=[{"type": "command/done", "kind": res.get("kind"), "text": out_text}],
                        notifications=notifications,
                    )
                command_id = result.get("messageId")
                done["command_id"] = command_id
            else:
                self.agent.client.session_prompt(
                    self.id, content_blocks(input_value), time_zone=time_zone
                )
            deadline = __import__("time").monotonic() + command_timeout_seconds
            while not done["value"]:
                remaining = deadline - __import__("time").monotonic()
                if remaining <= 0:
                    raise SdkProtocolError("timed out waiting for the turn to finish")
                n = sub.next(timeout=remaining)
                notifications.append(n)
                if on_notification is not None:
                    on_notification(n)
                if n.method == "session.event":
                    event = n.params.get("event")
                    if isinstance(event, dict):
                        events.append(event)
                        etype = event.get("type")
                        if etype == "assistant/message":
                            content = (event.get("message") or {}).get("content") or []
                            done["response"] = "".join(
                                str(b.get("text") or "")
                                for b in content
                                if isinstance(b, dict) and b.get("type") == "text"
                            )
                            done["finish"] = event.get("finishReason")
                        elif etype == "turn/finished":
                            done["value"] = True
                elif n.method == "session.query.completed":
                    if done.get("kind") == "prompt":
                        if done.get("command_id") in (None, n.params.get("commandId")):
                            done["response"] = str(n.params.get("finalResponse") or done["response"])
                            done["finish"] = str(n.params.get("finishReason") or done["finish"] or "")
                            done["value"] = True
            return RunResult(
                session_id=self.id,
                final_response=done["response"],
                finish_reason=done["finish"],
                events=events,
                notifications=notifications,
            )
        finally:
            sub.close()


def command_result_for_test(result: JsonObject) -> Dict[str, Any]:
    execution = result.get("execution") or {}
    return execution.get("result") or {}
