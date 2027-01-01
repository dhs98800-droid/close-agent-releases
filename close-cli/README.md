# close-cli -- the `close` command line (owns "the terminal interface")

The `close` executable: run the agent without a GUI, list tools, manage MCP and plugins, export sessions. It also ships a built-in TUI.

> Parent guide: `../AGENT_ATLAS.md`

## Subcommands (`src/main.rs`)

| Command | Purpose |
|---|---|
| `close ask` | Give the agent a task and stream the output |
| `close tools` | List registered tools (from the registry; do not hand-edit the list) |
| `close mcp` | MCP related (including `mcp serve`, which forwards to `close-mcp`) |
| `close plugin` | `add` / `list` / `remove` / `info` for WASM plugins |
| `close export` | Export a session |
| `close --version` | The version string is derived from the workspace `Cargo.toml` (do not hard-code the number in docs) |

## Files

- `src/main.rs`: clap subcommand definitions and dispatch
- `src/lib.rs`: logic reusable by the GUI / tests
- `src/tui/`: `app.rs` (state machine), `render.rs` (drawing), `store.rs` (session store),
  `undo.rs` (undo interaction), `refs.rs` (reference parsing), `panels.rs` (panels)
- `src/app_client.rs` (calls the local server), `src/tool_row.rs` (tool row rendering), `src/style.rs` (colors)

## Build and verify

```bash
cargo build --release -p close-cli
cargo test -p close-cli
./target/release/close --version
```
