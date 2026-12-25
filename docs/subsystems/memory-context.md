# Memory and context budget

The context window is a budget that the kernel accounts for explicitly, not a
growing transcript.

## Budget and pressure

- `close-core/src/context_budget.rs` holds the pure threshold functions for
  budget and pressure; `context_manager.rs` attributes prompt segments to
  tokens so the UI can show where the window went.
- `tokenizer.rs` counts tokens with the bundled vocabulary and has no external
  dependency. `output_truncate.rs` is the single decision point for cutting
  tool output.
- `compact_policy.rs` and `history_reduction.rs` define what is retained and
  the downgrade ladder; `prompts.rs` holds the summary templates.

## Project and long-term memory

- `memory_store.rs` stores project memory under the data directory; the
  `recall` tool reads it through the shared tool surface.
- `repo_map.rs` produces a compact file → symbol → dependency map; `close map`
  prints it and `close-core/tests/repo_map_10k.rs` checks large-repository
  behaviour.
- `categorize.rs` classifies sessions into folders/concerns as pure functions.

## Tests

`v110_context_budget.rs`, `v110_compact_policy.rs`, `v110_turn_outcome.rs`,
`r11_compaction.rs`, `r11_live_long_turn.rs` and `prompt_budget.rs` pin the
budget, compaction and truncation rules.
