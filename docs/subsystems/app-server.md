# App Server protocol

`close-app-server` is the transport-neutral wire protocol shared by the kernel
bridge and every front end. It deliberately does not depend on `close-core` or
`close-gui`.

## Modules

- `PROTOCOL_VERSION` lives in `close-app-server/src/protocol.rs`; a handshake
  sends `hello` and requires the major version to be equal in `hello_ack`.
- `command.rs` defines `ClientMessage`: `start_turn`, `cancel_turn`,
  `approve_tool`, `set_mode`, `shutdown`.
- `event.rs` defines `ServerMessage`: `turn_started`, `turn_finished` and the
  per-turn event sequence with `seq`.
- `server.rs` handles handshake, dispatch, ordered forwarding, backpressure and
  graceful shutdown.
- `transport/line.rs` and `transport/sse.rs` implement the two transports.
- `approval.rs` and `capability.rs` carry approval messages and capability
  declarations.

## Compatibility promise

The crate's `lib.rs` states the contract: messages do not rename fields, do not
delete fields and do not change field meaning. Additive, optional fields are the
extension mechanism. `close-core/src/app_server_bridge.rs` translates kernel
events into this protocol; `close-cli/src/app_client.rs` consumes it.

## Tests and docs

- Integration tests in `close-app-server/tests/` cover framing, both transports,
  ordering and approval round trips.
- The protocol documentation is read by
  `close-app-server/tests/doc_coverage.rs`, which checks that every `type` and
  `TAGS` entry matches the code in both directions.
