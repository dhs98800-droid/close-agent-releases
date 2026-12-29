# Glossary

Terms used across the code, tests and documentation of Close Agent.

| Term | Meaning |
|---|---|
| Turn | One user request and the agent loop that answers it, ending in a terminal outcome. |
| ReAct loop | The request → model → tool call → observation cycle in `close-core/src/agent/`. |
| Journal | The pre-write snapshot store in `close-core/src/journal/`; every write is recorded before it lands. |
| Trash | Recoverable delete location under the data directory (`<data>/close_trash/<task>/`). |
| Tool surface | The single registry of tools exposed to the model and every front end (`close-gui/src/tool_surface.rs`). |
| Core slice | The set of UI i18n keys every locale must translate; declared in `close-gui/i18n.manifest.json`. |
| Locale overlay | A `close-gui/web/i18n-<code>.js` file that extends the base en/zh catalogue. |
| App Server | The transport-neutral message protocol in `close-app-server` shared by kernel and front ends. |
| MCP | Model Context Protocol; Close acts as both client and server (`close-mcp`). |
| LSP | Language Server Protocol client in `close-lsp`; symbol queries fall back to text search. |
| WASM plugin | A capability-gated wasmtime module following `close-abi` v1. |
| Microkernel | L1 layer in `close-microkernel`: tasks, capabilities, IPC, scheduler, syscalls. |
| Atelier | The formal local autonomy and orchestration mode: contracts, hash-chained ledger, executable acceptance and the GUI mission workspace (`close-core/src/atelier.rs`, `close-cli/src/super_agent.rs`, `close-gui/web/close-missions.js`). The legacy Close conversation mode is disabled in the GUI; `close-gui/src/close_ops.rs` and `items.rs` remain its compatibility store. |
| Plan ledger | The evidence-backed checklist in `close-core/src/plan_ledger/`; completions must be earned. |
| Strategy ledger | Deterministic route changes after repeated failures (`close-core/src/strategy.rs`). |
| Approval fallback table | Deterministic decision table used when a judge times out (`close-core/src/fallback.rs`). |
| Red probe | A test run against the old tree proving a regression test fails before the fix. |
| Pairing record | The `.i18n.yaml` file holding section hashes for a bilingual document pair. |
