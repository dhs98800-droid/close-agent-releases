# Close (Beta) orchestration

Close (Beta) is the local orchestration mode: a persistent conversation ("item")
whose state is shared by the GUI, the CLI and the TUI. The mode stays labelled
Beta in the current release while its behaviour is hardened.

## Data model

- `close-gui/src/items.rs` owns the item rows in the same SQLite database the
  rest of the app uses; `close item list|show|new` reads and writes the same
  rows.
- `close-gui/src/close_ops.rs` is the local orchestrator: it plans steps,
  dispatches them to worker sessions and records results back onto the item.
- `close-gui/src/db.rs` stores items, tasks and the brief alongside sessions.

## Dispatch and state

`close item dispatch` asks the running app to start a session; a fresh CLI
process is not the agent, so dispatch never pretends to run a turn local to the
CLI. The GUI `close-rail.js` and `sidebar-ia.js` render the same items; the
CLI `close` subcommand opens the same conversation and either sends a turn or
shows status (`--status` prints item, tasks and brief).

The orchestrator contract is injected only for Close sessions by the runtime, so
ordinary chats do not pay for orchestration prompt text. Task status written by
the runtime is read back from the database, not inferred by the UI.

## Tests

`close-gui/tests/v312_close_mode_deep.rs`, `v140_items_sidebar.rs`,
`v305_todo_fab.rs` and `close-cli/tests/v312_close_cli_status.rs` pin item
ownership, state write-back, dispatch honesty and CLI status output.
