"""Error types for the Close Agent SDK."""


class JsonRpcError(Exception):
    """A JSON-RPC error response from the runtime."""

    def __init__(self, code, message, data=None):
        super().__init__(f"[{code}] {message}")
        self.code = code
        self.message = message
        self.data = data


class SdkProtocolError(Exception):
    """The runtime answered outside its documented protocol."""


class TransportClosedError(Exception):
    """The runtime subprocess is gone or unusable."""


class RequestTimeoutError(Exception):
    """A request exceeded its configured timeout."""
