# v3.0 event stream measurement record (2026-12-11)

Environment: main@99bc47d, local `target/debug/close-gui`, isolated `CLOSE_CODE_HOME=/tmp/close-qa-home`,
fixed `CLOSE_API_TOKEN`, built-in browser opened `http://127.0.0.1:8787`.

## Measured network behavior

| Request | Result |
|---|---|
| `GET /events` (EventSource) | 200, connection held open; every AgentEvent arrives immediately |
| `POST /app-server/events` | **404** (the backend has no such route; only app.js in the whole repository mentions it) |
| `GET /api/sessions/running` | polled every ~2s |
| `GET /api/subagents` | polled every ~2s |
| `GET /api/jobs` | polled every ~2s |
| `GET /api/workspace/stream` | long polling, about one round every 1.2s |

## Timing measurements (in-page probes: EventSource frame timestamps vs MutationObserver card insertion timestamps)

- `tool_call_preparing` and card insertion in the same millisecond;
- `tool_call_started` -> card with arguments <= 64ms;
- `tool_call_finished` and status finalization in the same millisecond.

Conclusion: **the text stream and the tool stream are already event-driven; there is no 3-second batch delay**.

## Three independent reasons the protocol stream was empty

1. The client path was written as `/app-server/events`, while the backend only provides `GET /api/events`;
2. The client used `POST` + ndjson, while the backend is `GET` + SSE;
3. The backend's first frame `type` is `hello`, while the client only handles `hello_ack`, so even if connected it would never enter live.

## The real defect derived from this

"Half a beat late" comes from **polling in the right sidebar/top bar**: subagents, background jobs, running sessions and the workspace stream only refresh
every 2-3 seconds. They should be driven by the protocol stream (`appServerSubscribe` is already written, but the stream was dead).

## Phase 1 acceptance statement (revised accordingly)

- Once the protocol stream is connected, the sidebar/subagents/background jobs no longer depend on 2-3s polling;
- No `hello` within 5 seconds, or the stream breaks -> fall back to `/events` + polling, and the interface stays usable;
- After recovery it returns to the event stream automatically (one degradation must not mean giving up forever);
- No duplicate rendering at the switch moment (dedupe by turn_id/seq).
