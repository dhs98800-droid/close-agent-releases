# Workspace protocol (v1.0.109-C)

> This document is a **contract**, not an explanation. Before changing
> `WorkspaceItem` / `PROTOCOL_VERSION` in `close-core/src/workspace.rs`, you must read it.
>
> Background: the workspace of 1.0.107-1.0.108 was "a tool broadcasts an event and hopes the page catches it".
> Once the page drops a frame, is occluded, or is reloading, the tool burns its entire budget. 1.0.109 changes this path
> into **a server-side queue + a sequenced item log + panel pull-to-claim**, with the interface demoted to a renderer.

## 1. Three sentences

1. **Tools do not deliver, they only enqueue.** `workspace_open/act/read` park the request in the server-side queue,
   then wait for the answer; delivery is completed by the panel actively pulling.
2. **The log is responsible for "what happened", the queue for "what can be done now".** The former is replayable and renderable,
   the latter carries ownership and is executable. The two **must never be mixed**: replaying the log must never trigger an action.
3. **The interface is a renderer.** The panel does only two things: render the log by `item.type`, and claim by `pending`
   and execute.

## 2. Two streams

`GET /api/workspace/stream?since=<cursor>&claim=<panelId>&wait_ms=<n>`

| Field | Meaning | Use |
|---|---|---|
| `protocol` | Protocol version (currently **2**) | The page handshakes first; on a version mismatch it refuses to drive |
| `cursor` | The largest sequence number the server has assigned | The client remembers it as `since` |
| `items[]` | Log entries with sequence > `since` | **Render** |
| `truncated` | `since` falls outside the log window | The client must reset its render state |
| `pending[]` | Requests this panel can claim right now (including the `claim` field) | **Execute** |
| `desired_seq` / `desired` | The idempotent fallback slot for `open` | Delivered in the same poll as the log |
| `claimed_by` | The claimer recorded by the server | Diagnostics |

`wait_ms` is long polling: when there is nothing to give, the server **holds** the call (max 10 s, 60 ms granularity),
refreshing the heartbeat throughout. In steady state the client therefore needs no `setInterval` at all --
an occluded WebKit throttles timers, not the callbacks of requests already issued.

## 3. item shape

```json
{"type":"request",  "seq":1, "request_id":"...", "kind":"read|act|open",
 "payload":{...}, "timeout_ms":12000, "arrived_ms":0}
{"type":"answered", "seq":2, "request_id":"...", "ok":true, "result":{...}}
{"type":"expired",  "seq":3, "request_id":"...", "reason":"why it failed"}
{"type":"deferred", "seq":4, "request_id":"..."}
```

- `request` is written when parked, **before** any delivery.
- The `result` of `answered` is exactly the JSON text returned by the page, and is also the tool's return value -- so the log and what the model
  sees cannot disagree.
- The `reason` of `expired` and the sentence the tool receives **are the same string**.
- `deferred` is used only for the desired fallback of `open` (it is idempotent, so a second channel is allowed).

Sequence numbers strictly increase and are never reused; this is the precondition that makes `since=<cursor>` safe.

## 4. Claim rules (exclusive execution)

A request can belong to only one panel at a time.

| State | Who asks `claim` | Result |
|---|---|---|
| Unclaimed | any panel | `new` -- it belongs to it |
| Claimed by itself, < 1.5 s | itself | `skip` |
| Claimed by itself, >= 1.5 s | itself | `redeliver` -- it may have reloaded and forgotten |
| Claimed by itself, no timestamp | itself | `redeliver` |
| Claimed by another, < 6 s | other panels | `skip` |
| Claimed by another, >= 6 s | other panels | `steal` -- that page is already dead |

Constants: `REDELIVER_MS = 1500`, `CLAIM_TTL_MS = 6000`
(`close-gui/src/workspace.rs`; the pure function `claim_decision()` has unit tests).

`POST /api/workspace/result` accepts `{request_id, owner, result}`. When `owner` differs from the claimer recorded
by the server it is **still accepted** (first answer wins), but a warn is written --
two windows fighting over the same request is an observable event, not silent contention.

## 5. Failure semantics (no lying allowed)

| Case | What the tool sees | Duration |
|---|---|---|
| Panel online | the page's JSON | immediate |
| Panel online but does not answer | `did not answer within N ms` + "already resent twice" | <= the tool budget |
| Heartbeat expired (occlusion / JS dead) | same as above, but states "last heartbeat N ms ago" and tells the user to bring it to the front / reopen the app window | **<= 2.5 s** |
| No panel has ever been in the process | "No panel has ever connected" | <= 2.5 s |
| `open` with nobody answering | `{ok:true, via:"state-sync"}` + log `deferred` | <= 3.75 s |

## 6. Client contract (copy this when writing a new client)

1. `GET /hello` to get `protocol`; if it is not 2, do not drive the panel.
2. Remember `cursor` (this implementation stores it in `localStorage` under `close.workspace.v1`).
3. Loop `GET /stream?since=cursor&claim=<your own stable id>&wait_ms=1200`;
   on success **send again immediately**, on failure back off exponentially (600 ms -> 4 s).
4. `items` in ascending `seq` order **only render**; if `truncated` is true, reset the render state and refetch from 0.
5. Execute only `pending` entries whose `id` has not been seen before (this implementation dedups with 128 entries in `JOB.seen`).
6. After executing, `POST /result` with your own `owner`.
7. **Never** execute actions from `items` -- that is replaying history and will click twice.

## 7. Change rules

- Change the item shape / add or remove fields -> `PROTOCOL_VERSION` + 1, and synchronize section 3 of this document.
- Add a capability (such as `annotate`) -> add it to `CAPABILITIES`, and the page checks existence via `hello.capabilities`.
- Old page meeting a new server: whenever `protocol` differs it must degrade to read-only; no guessing.
- `api_desired` is kept as a compatibility entry (no cursor, lists only pending items); new code uses `api_stream`.

## 8. Known boundaries

- The log is **in-process** and empty after a restart; replay across restarts relies on SQLite session history and is outside this protocol.
- The log is capped at 256 entries; beyond that `truncated` is true and the client resets instead of catching up.
- Pixel-level screenshots are still unavailable (cross-origin iframe); the embedded page proxy can only read the DOM -- that is the browser's same-origin model,
  unrelated to the protocol.
