"""Small dataclasses parsed from the Close SDK JSON-RPC protocol."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional

JsonObject = Dict[str, Any]


@dataclass
class ServerInfo:
    name: str
    version: str


@dataclass
class InitializeResult:
    server_info: ServerInfo

    @classmethod
    def from_json(cls, raw: JsonObject) -> "InitializeResult":
        info = raw.get("serverInfo") or {}
        return cls(
            server_info=ServerInfo(
                name=str(info.get("name") or "close-agent-sdk-runtime"),
                version=str(info.get("version") or "0.0.0"),
            )
        )


@dataclass
class Notification:
    method: str
    params: JsonObject = field(default_factory=dict)
    session_id: Optional[str] = None

    @property
    def payload(self) -> JsonObject:
        return self.params

    @classmethod
    def from_frame(cls, frame: JsonObject) -> "Notification":
        method = str(frame.get("method") or "")
        params = frame.get("params")
        if not isinstance(params, dict):
            params = {}
        sid = params.get("sessionId")
        return cls(method=method, params=params, session_id=sid if isinstance(sid, str) else None)


@dataclass
class SessionStatus:
    session_id: str
    status: str


def content_blocks(input_value: Any) -> List[JsonObject]:
    """Normalize a string, block dict or list of blocks into contentBlocks."""
    if isinstance(input_value, str):
        return [{"type": "text", "text": input_value}]
    if isinstance(input_value, dict):
        return [dict(input_value)]
    if isinstance(input_value, (list, tuple)):
        return [dict(b) for b in input_value]
    raise TypeError("input must be a string, a content block dict or a list of blocks")


def block_text(content_blocks_value: Any) -> str:
    blocks = content_blocks(content_blocks_value)
    parts = []
    for block in blocks:
        if block.get("type") == "text":
            parts.append(str(block.get("text") or ""))
        else:
            parts.append(json_dumps(block))
    return "".join(parts)


def json_dumps(value: Any) -> str:
    import json

    return json.dumps(value, ensure_ascii=False)
