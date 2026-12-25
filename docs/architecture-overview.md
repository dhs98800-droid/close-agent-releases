# Architecture

Close Agent is one local process tree built from small Rust crates plus a
build-free web client. The same kernel serves the desktop window, the browser
UI, the terminal TUI and the `close` CLI. This page is the map; the per-module
detail lives in `AGENT_ATLAS.md` and under `docs/subsystems/`.

## Layers

| Layer | Crates / paths | Responsibility |
|---|---|---|
| L0 kernel | `close-core/src/` | ReAct loop, tools, providers, prompts, context budget, safety, journal, sandbox policy |
| L1 microkernel | `close-microkernel/src/` | Tasks, capabilities, IPC, scheduler, syscalls, platform trait |
| Plugin host | `close-plugins/src/`, `close-abi/src/` | wasmtime host, capability-gated host functions, ed25519 signing, ABI v1 |
| Runtime | `close-runtime/src/` | Wires the microkernel and plugin manager into one runtime |
| Wire protocol | `close-app-server/src/` | Transport-neutral messages shared with any front end |
| Local service | `close-gui/src/` | axum HTTP/SSE server, SQLite + FTS5 store, agent worker thread, embedded web UI |
| Front ends | `close-gui/web/`, `close-cli/src/`, `close-app/src/` | Web UI, `close` CLI + TUI, Tauri desktop shell |
| Integration | `close-mcp/src/`, `close-lsp/src/` | MCP client/server and LSP client |

The dependency direction is one-way: `close-app-server` depends on neither the
kernel nor the GUI, and `close-gui` depends on `close-core` through the shared
tool surface in `close-gui/src/tool_surface.rs`.

## Request flow

```text
GUI / TUI / CLI
      |  HTTP / SSE or in-process command
      v
close-gui::state  --command-->  close-gui::runtime  -->  close-core::agent
      ^                                                        |
      |  AgentEvent (SSE broadcast)                            | tool calls
      +--------------------------------------------------------+
                                                               v
                                       journal -> sandbox policy -> tools -> provider
```

1. A front end sends a task (`POST /api/chat` or a command on the app-server).
2. `close-gui/src/runtime.rs` runs the agent turn on a worker thread and
   `close-core/src/agent/` drives the ReAct loop.
3. Every write is pre-imaged by `close-core/src/journal/`; deletes move to the
   trash under the data directory.
4. Tool calls are classified by `close-core/src/safety/` and gated by
   `approval.rs` / `sandbox.rs`. The default build compiles the kernel sandbox
   chain on all three desktop platforms (Seatbelt / bwrap→Landlock / Windows
   ACL, fail-closed when probing fails); `platform-native` is only the optional
   PTY feature.
5. Events flow back as `AgentEvent` values, persisted to SQLite and broadcast to
   the UI over SSE.

## Storage and state

- `close-gui/src/db.rs` owns SQLite + FTS5 (sessions, messages, plans, usage).
- `close-core/src/paths.rs` is the single decision point for config, data,
  journal, trash and database locations; `CLOSE_CODE_HOME` and
  `CLOSE_CODE_DATA_DIR` move them for tests.
- `close-core/src/config/` keeps layered configuration with hot reload;
  provider keys live in the OS keychain via `close-core/src/secrets.rs`, not in
  `config.toml`.

## Front-end structure

`close-gui/web/` is plain HTML/CSS/JS with no build step and no npm. The client
is five slices loaded in a fixed order (`app-core.js`, `app-chat.js`,
`app-tools.js`, `app-sessions.js`, `app-shell.js`), each capped at 4000 lines,
plus small feature modules. Every browser asset is registered in
`EMBEDDED_ASSETS` in `close-gui/src/server.rs` and requested by
`close-gui/tests/v105_static_assets.rs`.

The UI catalogue lives in `close-gui/web/i18n-core.js` (en and zh, complete) and
nine locale overlays; see `docs/subsystems/gui.md`.

## Testing and gates

The suite is the contract: `cargo test --workspace` plus the static gates in
`scripts/` (map, doc claims, i18n docs, brand, local-only audit, platform audit,
workflow audit, runtime lock, source package verification). See
`docs/testing.md` for commands and `AGENT_ATLAS.md` for which test pins which
behaviour.
