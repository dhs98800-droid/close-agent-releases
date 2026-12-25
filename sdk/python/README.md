# Close Agent Python SDK

Synchronous Python client for the Close Agent SDK runtime (`close sdk`). It
speaks newline-delimited JSON-RPC 2.0 over the subprocess stdio with a
low-level client / high-level agent layout:

| Module | Role |
|---|---|
| `close_sdk.client` | `CloseClient` — spawns `close sdk`, initialize, requests, notifications, server-to-client approval/question handling, bounded shutdown ladder |
| `close_sdk.api` | `CloseAgent` / `Session` — high-level `run()` collecting events until the turn finishes; slash-command support |
| `close_sdk.models` | dataclasses and content-block helpers |
| `close_sdk.errors` | `JsonRpcError`, `TransportClosedError`, `SdkProtocolError`, `RequestTimeoutError` |

Pure standard library (Python 3.9+), no third-party dependencies.

## Quick start

```python
from close_sdk import CloseAgent, CloseAgentConfig

cfg = CloseAgentConfig(provider="mock", model="mock-model")
with CloseAgent(cfg) as agent:
    result = agent.run("hello")
    print(result.final_response, result.finish_reason)
```

Set `close_bin` (or `CLOSE_BIN`) to the `close` executable. The runtime
inherits the caller environment, so `CLOSE_CODE_HOME` / `CLOSE_CODE_DATA_DIR`
isolate tests from the real `~/.close-code`.

## Protocol surface

Requests: `initialize`, `session/prompt`, `session/query`, `session/resume`,
`session/wait`, `session/working-directory/get`, `session/working-directory/set`,
`shutdown`. Notifications: `session.event`, `session.status`,
`session.query.completed`, `user-question.cancelled`. Server requests:
`approval/request` (enable with `approval_requests=True` +
`on_approval_request` returning `allowed-once` / `rejected` / `cancelled`) and
`user-question/ask` (enable with `user_questions=True` +
`on_user_question`).

## Tests

```bash
CLOSE_BIN=/path/to/close python3 -m unittest discover -s tests -v
```
