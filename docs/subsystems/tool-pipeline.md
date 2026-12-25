# Tool pipeline

Every tool is registered once and exposed through one shared tool surface to the
GUI runtime, the CLI, `close ask` and the TUI.

## Registry

- `close-core/src/tool.rs` defines the `Tool` trait and `ToolRegistry`.
- `close-core/src/tools/mod.rs` owns `BUILTIN_TOOL_NAMES`,
  `MODEL_EXPOSED_TOOLS`, `TOOL_ALIASES` and `ALIAS_RETIRED`. There is one file
  per tool under `close-core/src/tools/`.
- Registered names are 84 (including the capability-gated read_media); the model
  sees the exposed subset and retired names still execute according to their
  own implementation. `AGENT_ATLAS.md` states
  the counts and `close-core/tests/tool_surface_audit.rs` checks them against
  the source table.
- `close-gui/src/tool_surface.rs` merges built-ins with `recall`, Close ops,
  MCP tools, WASM plugin tools and background job tools. `close-cli/src/shared.rs`
  and `close-tools` read the same surface, pinned by
  `close-cli/tests/g07_tool_surface_parity.rs`.

## Execution order

1. Parse and validate arguments; an empty-argument call must return an
   actionable error (`tool_surface_audit.rs` checks every tool).
2. Classify risk in `safety.rs`; high-risk calls wait for approval in
   `approval.rs` and time out through `fallback.rs`.
3. Run through the capability policy and sandbox (`sandbox.rs`) and the tool
   concurrency cap (`tool_gate.rs`) and per-call timeout (`tool_timeout.rs`).
4. Journal file writes and deletes in `journal.rs` before they touch disk.
5. Truncate large output at the single decision point `output_truncate.rs`.

## Tool text

The sentence a front end prints for a call comes from the one table
`close-core/data/tool-text.json`, generated into
`close-gui/web/tool_text.js` and read by the CLI through `tool_text.rs` and
`close-cli/src/tool_row.rs`. The table carries complete `zh` and `en`
columns; non-Chinese terminal locales use the `en` table so a tool row never
falls back to Chinese. `gen_tool_text.rs` regenerates the JS module and a test
fails on drift.

## Adding a tool

Add the module, register the name, decide visibility, add its capability table
row, write its contract test, and run `python3 scripts/map-check.py .`.
Never hand-edit generated tool docs.
