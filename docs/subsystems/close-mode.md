# Atelier orchestration (legacy Close mode)

Atelier is the formal local autonomy and orchestration mode of Close Agent: a
deterministic kernel around model roles (frozen contracts, hash-chained ledger,
executable acceptance gates, witnesses, landing) driven by `close super` and
`close mission`, with a read-only mission workspace opened from the GUI
**Atelier** entry. The legacy Close conversation mode (items → tasks → brief)
is disabled in the GUI; `close close` and `close item` remain compatibility
shims and its data model is kept for migration.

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

The Atelier mission prompts and the legacy orchestrator contract are injected
only for their own sessions by the runtime, so ordinary chats do not pay for
orchestration prompt text. Task status written by
the runtime is read back from the database, not inferred by the UI.

## Tests

`close-gui/tests/v312_close_mode_deep.rs`, `v140_items_sidebar.rs`,
`v305_todo_fab.rs` and `close-cli/tests/v312_close_cli_status.rs` pin the legacy
compatibility layer, while `close-gui/tests/v510_mission_view.rs`,
`close-cli/tests/v510_atelier_e2e.rs` and `v500_super.rs` pin Atelier.
