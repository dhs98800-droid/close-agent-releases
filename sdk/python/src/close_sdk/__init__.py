"""Close Agent Python SDK.

Drives a Close Agent runtime over newline-delimited JSON-RPC 2.0 by launching
"close sdk" as a subprocess. Layout: CloseClient (low-level protocol client),
CloseAgent (high-level run API), Session, errors and models. Pure standard library (Python 3.9+).
"""

from .api import CloseAgent, CloseAgentConfig, RunResult, Session
from .client import CloseClient, CloseClientConfig
from .errors import JsonRpcError, SdkProtocolError, TransportClosedError
from .models import (
    InitializeResult,
    Notification,
    ServerInfo,
    SessionStatus,
)

__all__ = [
    "CloseAgent",
    "CloseAgentConfig",
    "CloseClient",
    "CloseClientConfig",
    "InitializeResult",
    "JsonRpcError",
    "Notification",
    "RunResult",
    "SdkProtocolError",
    "ServerInfo",
    "Session",
    "SessionStatus",
    "TransportClosedError",
]
