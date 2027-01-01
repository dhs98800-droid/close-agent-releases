# close-app-server protocol v1.2

Date: 2026-12-12 (2026-12-15 4.0 revision: title aligned with `PROTOCOL_VERSION = ProtocolVersion::new(1, 2)`; the 1.2 `serve` messages are in sections 2/5). Baseline: R18. Implementation: `close-app-server`.

This document only writes down messages that **have tests**. `tests/doc_coverage.rs` reads this file:

1. every `type` in the message table must appear in `ClientMessage::TAGS` / `ServerMessage::TAGS`, and vice versa;
2. the "Test" column of every row must point at a `fn` that really exists (in `src/` or `tests/`).

Run it once to see the check result:

```
cargo test -p close-app-server --test doc_coverage -- --nocapture
```

## 1. Version policy

The version is `major.minor`; the handshake takes the **lower minor that both sides understand**, and differing majors are refused outright.

- **Adding a field does not bump the major**: the field must be optional (`serde(default)` + not serialized when absent); old clients ignore it.
- **Adding a new message tag does not bump the major**: old clients error on unknown tags, so a new tag is sent only when both sides have declared support (see section 5).
- **Removing a field, changing a field's meaning, or adding a required field = bump the major**.
- Everything added in 1.1 is an optional field or a new tag: `id`, `command_ack`, `approval_request` / `approval_response`, `resume`, `capabilities`, `error.hint`, `turn_finished.detail`.
- R24 added two more **optional** fields (major unchanged, old clients ignore them):
  - `tool_call_started.args.full`: when the serialized arguments do not exceed 8 KiB, the whole thing arrives with the frame. The preview is only 200 characters, and the frontend cannot count the patch's `+17 -0` from it; when the whole thing arrives it counts the payload it actually sees. Calls over 8 KiB only have the preview, and the frontend must write the count as "unknown" -- it must not count half a patch.
  - `tool_call_finished.result`: the error message on failure, or the beginning of the output on success (<= 4 KiB). The frontend writes the failure reason at the end of the call's own row, so this text must arrive with the result.

## 2. Message table

### 2.1 client -> server

| Message | Required fields | Optional fields | Test |
|---|---|---|---|
| `hello` | `protocol_version` | `id`, `client_name` | `handshake_answers_hello_with_hello_ack_first` |
| `start_turn` | `turn_id`, `prompt` | `id`, `mode` | `duplicate_start_returns_the_same_turn` |
| `cancel_turn` | `turn_id` | `id`, `reason` | `cancel_is_acked_and_cancelled_is_emitted_once` |
| `approve_tool` | `call_id`, `decision` | `id` | `approve_tool_round_trips` |
| `approval_response` | `id`, `decision` | none | `approval_allow_deny_timeout_and_duplicate_response` |
| `set_mode` | `mode` | `id` | `eight_concurrent_requests_are_correlated_by_id` |
| `resume` | `turn_id`, `from_seq` | `id`, `session` | `resume_replays_the_missing_suffix_and_only_an_overflow_resyncs` |
| `shutdown` | none | `id` | `shutdown_stops_reading_the_commands_queued_behind_it` |
| `authenticate` | `token` | `id` | `v12_client_and_server_messages_round_trip` |
| `ping` | none | `id` | `v12_client_and_server_messages_round_trip` |
| `create_session` | `session_id` | `id`, `title`, `cwd` | `v12_client_and_server_messages_round_trip` |
| `submit_turn` | `session_id`, `turn_id`, `prompt` | `id`, `mode` | `v12_client_and_server_messages_round_trip` |
| `list_sessions` | none | `id`, `include_archived` | `v12_client_and_server_messages_round_trip` |

**v3.2 / protocol 1.2 (`close serve` resident daemon).** 1.2 only adds message tags and optional fields; a 1.1 client that negotiates down to 1.1 keeps working as before. A daemon connection must first send `authenticate` (token from `serve.json` / `CLOSE_SERVE_TOKEN` / `--token-file`), then `hello`; `ping` returns `pong` (health/queue depth); `create_session` persists to the database and records the cwd in `serve.db`; `submit_turn` queues FIFO per session, the queue and the per-turn event log are persisted, queued turns that had not started resume automatically after a process restart, and a turn killed while running gets `error{code:"daemon_restart"}` + `turn_finished{reason:"error"}` written in on recovery; `resume` replays persisted events after `from_seq` and subscribes to subsequent live events. `shutdown` makes the daemon exit gracefully. The same port also serves `GET /healthz`, `/readyz`, `/version` (without leaking the token).

**v3.0.5 changes (B-09 / B-10).** Two fields that used to be "accepted and ignored" now have explicit semantics:

- `resume.session`: this server serves only one session. After the host names it with `Server::with_session("...")`, the field may hold that name; anything else receives a `session_unsupported` error (it is no longer silently taken as "it's my session"). An empty name still works as before. See `a_resume_that_names_a_foreign_session_is_refused_not_ignored`.
- `shutdown.id`: when an id is given, the server sends one `command_ack { command: "shutdown", request_id: id }` before closing, so the client knows it was seen instead of guessing "maybe it got lost". Without an id no ack is sent (there is no correlation id to echo back). See `shutdown_acks_its_correlation_id_before_it_closes`.

The `id` of `approval_response` is both the approval id and the request correlation id: one message can only have one `id`, and echoing the approval id is exactly what lets the frontend match the ack back to that click.

### 2.2 server -> client

| Message | Key fields | Test |
|---|---|---|
| `hello_ack` | `protocol_version`, `server_version`, `capabilities`, `request_id` | `hello_ack_round_trips` |
| `turn_started` | `turn_id`, `seq`, `mode`, `request_id` | `turn_started_round_trips` |
| `message_delta` | `turn_id`, `seq`, `text` | `message_delta_round_trips` |
| `tool_call_started` | `turn_id`, `seq`, `call_id`, `name`, `args` (optional `args.full`: the full arguments) | `tool_call_started_round_trips` |
| `tool_call_finished` | `turn_id`, `seq`, `call_id`, `ok`, `duration_ms` (optional `result`: failure reason / beginning of output) | `tool_call_finished_round_trips` |
| `plan_updated` | `turn_id`, `seq`, `items` | `plan_updated_round_trips` |
| `context_compacted` | `turn_id`, `seq`, `tokens_before`, `tokens_after`, `level` | `context_compacted_round_trips` |
| `narration` | `task_id`, `call_id`, `text` | `narration_round_trips_with_the_fixed_shape` |
| `error` | `code`, `message`, `retryable`, `hint`, `request_id` | `four_error_fixtures_match_the_real_paths` |
| `command_ack` | `command`, `request_id`, `turn_id`, `duplicate` | `command_ack_round_trips` |
| `approval_request` | `turn_id`, `seq`, `id`, `tool`, `args_digest`, `expires_at` | `approval_allow_deny_timeout_and_duplicate_response` |
| `turn_finished` | `turn_id`, `seq`, `reason`, `detail` | `turn_finished_round_trips` |
| `pong` | `status`, `version`, `protocol_version`, `uptime_ms`, `sessions`, `queue_depth`, `request_id` | `v12_client_and_server_messages_round_trip` |
| `session_created` | `session_id`, `title`, `created_at`, `request_id` | `v12_client_and_server_messages_round_trip` |
| `session_list` | `sessions[]` (`session_id`, `title`, `created_at`, `updated_at`, `cwd`, `running`, `queued`), `request_id` | `v12_client_and_server_messages_round_trip` |

`seq` starts at 1 and increases independently per turn; `seq: 0` is used only for protocol-level errors (belonging to no turn).

## 3. Sequence (including disconnect and catch-up)

```
client                                     server
  |  hello {id:h1, protocol_version:1.1}     |
  |----------------------------------------->|
  |  hello_ack {request_id:h1, capabilities} |
  |<-----------------------------------------|
  |  start_turn {id:r1, turn_id:t1, prompt}  |
  |----------------------------------------->|
  |  command_ack {request_id:r1, duplicate:false}
  |  turn_started {seq:1, request_id:r1}     |
  |  message_delta {seq:2}                   |
  |  tool_call_started {seq:3}               |
  |  approval_request {seq:4, id:ap1}        |
  |<-----------------------------------------|
  |  approval_response {id:ap1, allow_once}  |
  |----------------------------------------->|
  |  command_ack {request_id:ap1}            |
  |  tool_call_finished {seq:5}              |
  |         x  connection dropped (the client only received seq<=2)
  |                                          |
  |  hello {id:h2}                           |
  |----------------------------------------->|
  |  resume {id:rs1, turn_id:t1, from_seq:2} |
  |----------------------------------------->|
  |  command_ack {request_id:rs1}            |
  |  tool_call_started {seq:3}   (re-sent)   |
  |  approval_request {seq:4}                |
  |  tool_call_finished {seq:5}              |
  |  turn_finished {seq:6, cancelled}        |
  |<-----------------------------------------|
```

## 4. Error model

Uniform shape: `{ code, message, retriable, hint }`. `code`, `retriable` and `hint` are stable; `message` is for humans and may change.

| code | retriable | Trigger | Suggested action |
|---|---|---|---|
| incompatible_protocol_version | false | different major | upgrade one side |
| handshake_required | true | a command sent before hello | send hello first, then resend |
| already_handshaked | false | a second hello on the same connection | open a new connection |
| invalid_command | false | a required field is empty | fill in the field |
| unknown_command | false | unknown type | check against this document |
| unknown_turn | false | resuming a turn that never started | use a turn_id of this session |
| resync_needed | true | the requested seq has been evicted from the ring buffer | drop the local cache and rebuild |
| approval_expired | false | constructed when the host sweeps expired approvals (`expire_approvals`); the server itself does not send it proactively | issue the tool call again |
| approval_unknown | false | the approval id does not exist | wait for a new approval_request |
| session_unsupported | false | `resume.session` names a session this connection does not serve (v3.0.5 B-09) | leave that field empty, or start a separate server for that session |
| handler_error | false | the handler / domain layer failed and its custom code is not in this table (v3.0.5 B-11) | read `message`: it keeps the original code and reason |

**B-11: the code table is closed.** Previously the `code` returned by a handler was a free string: the frontend had no branch to write, and one typo in a handler equaled inventing a new code. Now all domain errors pass through `ErrorCode::from_wire`: codes known to this table pass through unchanged, everything else collapses to `handler_error`, with the original code and explanation put back into `message` (of the form `some_new_thing: the domain said no`), together with that code's `hint`. The frontend only needs to branch on this table. See `an_unknown_domain_code_collapses_to_handler_error_and_keeps_its_words` and `the_error_table_is_closed_and_every_code_has_a_wire_spelling`.

Four typical errors each have a fixture (`close-app-server/tests/fixtures/errors/`): version mismatch, unknown command, approval expired, turn not found; `four_error_fixtures_match_the_real_paths` checks the fixtures against the real generation paths at the same time.

## 5. Capability table

`hello_ack.capabilities` are the capability names this build implements. The frontend degrades according to it; it must not probe.

| Capability | Meaning | Implementation evidence |
|---|---|---|
| request_id | ack / error / turn_started echo the request id | `eight_concurrent_requests_are_correlated_by_id` |
| resume | resend from from_seq+1; resync only on eviction | `resume_replays_the_missing_suffix_and_only_an_overflow_resyncs` |
| approval | approval is a first-class message; timeout fails closed | `approval_allow_deny_timeout_and_duplicate_response` |
| cancel | cancel is always acked, cancelled is sent only once | `cancel_is_acked_and_cancelled_is_emitted_once` |
| idempotent_start | resending the same turn_id does not create a turn | `duplicate_start_returns_the_same_turn` |
| error_hint | every protocol error has a hint | `every_advertised_capability_has_a_mechanism` |
| serve | v1.2 daemon: authentication, ping, sessions and a persistent queue | `v12_negotiates_down_and_advertises_serve_capability` |

There is no `image`, no `canvas`: the protocol has no message carrying an image or a canvas, and declaring one would be a lie.

## 6. Compatibility and boundaries

- **1.0 clients**: send no `id`, do not know `capabilities`, do not call `resume`. After negotiating down to 1.0 the server **does not send `command_ack`**; `approval_request` is sent by the handler, and a handler for a 1.0 session should not use it. The stream it sees is identical to R17. See `a_legacy_client_runs_a_turn_with_only_the_minimal_fields`.
- **1.1 clients**: receive acks; `start_turn` / `cancel_turn` / `approval_response` are each correlated.
- **Reconnect**: `resume` only fills in events, it does not restart the turn; terminal events appear only once in the log, and resending never duplicates them. An embedding host must let the old and new connections share the same `SessionState` (`Server::with_state`); `Server::new` is an empty session every time.
- **Restart**: the ring buffer and the turn table are both in memory. A process restart is not a reconnect; state is lost. Recovering across processes would need persistence, which this crate does not do.
- **Approval timeout**: on expiry it is denied automatically; the turn ends with `turn_finished { reason: "error", detail: "approval_timeout" }`. A host without a background timer needs to call `expire_approvals` in its own loop.
- **Cancel**: the server is responsible only for the ack, deduplication and "the terminal state is sent only once"; `turn_finished` is sent by the handler using `TurnStream` (ownership of seq remains with the handler).
- **Transport**: JSONL and SSE are two framings of the same set of messages. SSE writes `data: <json>` single-line frames, consistent with the GUI's existing `/api/events`; reading tolerates comments, `event:`, `id:` and multi-line data.
