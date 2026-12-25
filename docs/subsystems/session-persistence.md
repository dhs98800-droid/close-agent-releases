# Session persistence

Conversations, messages, plans, usage and the full-text index live in one
SQLite database; file changes live in the journal and trash directories.

## Schema and search

- `close-gui/src/db.rs` owns the schema and migrations. Messages are searchable
  through the FTS5 virtual table `message_fts` (invariant I6).
- `search_all` is the unified search entry used by the GUI and
  `close session search`; it queries titles and `message_fts`, returns grouped
  snippets with message locations, and keeps the index in sync across write,
  fork, truncate, delete and compaction.
- `close-gui/src/state.rs` holds in-memory session state and writes through
  to the database; legacy databases are migrated and a missing index is rebuilt
  instead of returning a 500.
- `close-cli/src/tui/store.rs` persists TUI conversations through the same
  rows so the terminal and the app share one history.

## Journal, trash and undo

- `close-core/src/journal/` records a pre-image of every file a turn is
  about to write or delete before the change happens (invariant I2).
- Deletes move into `<data>/close_trash/<task>/`; rollback restores files,
  including after a hard kill mid-commit and under concurrent commits.
- `close-core/src/paths.rs` is the one place that computes the config, data,
  journal, trash and database locations; `CLOSE_CODE_HOME` and
  `CLOSE_CODE_DATA_DIR` redirect them.

## Export and offline replay

`close-gui/src/export.rs` and `close export` write a session as structured JSON
or Markdown that can be replayed offline. `close-gui/src/outcome_history.rs`
keeps terminal outcomes attached to the transcript.

## Tests

`journal_isolation.rs`, `journal_midcommit_kill.rs`, `undo_after_restart.rs`,
`close-gui/tests/v312_g08_search.rs` and `close-cli/tests/v312_g08_search_cli.rs`
pin the persistence and search contracts.
