# Subsystems

Each page here describes one subsystem at the level of a contributor who needs
to change it: entry points, invariants, tests, and failure modes. The module
index lives in `AGENT_ATLAS.md`; the layer overview is `docs/architecture-overview.md`.

| Subsystem | Document | Primary files |
|---|---|---|
| Microkernel and capabilities | `docs/subsystems/microkernel.md` | `close-microkernel/src/` |
| WASM plugins and signing | `docs/subsystems/plugins.md` | `close-plugins/src/`, `close-abi/src/`, `close-runtime/src/` |
| Agent loop and turn outcomes | `docs/subsystems/agent-loop.md` | `close-core/src/agent/`, `turn_outcome.rs`, `plan_ledger.rs` |
| Tool pipeline | `docs/subsystems/tool-pipeline.md` | `close-core/src/tool.rs`, `tools/`, `close-gui/src/tool_surface.rs` |
| Model providers | `docs/subsystems/providers.md` | `close-core/src/providers/`, `openai_provider.rs`, `thinking.rs` |
| Session persistence | `docs/subsystems/session-persistence.md` | `close-gui/src/db.rs`, `close-core/src/journal/` |
| Sandbox and approval | `docs/subsystems/sandbox.md` | `close-core/src/sandbox/`, `approval.rs`, `safety.rs` |
| App Server protocol | `docs/subsystems/app-server.md` | `close-app-server/src/` |
| MCP and LSP | `docs/subsystems/mcp-lsp.md` | `close-mcp/src/`, `close-lsp/src/` |
| Web GUI and i18n | `docs/subsystems/gui.md` | `close-gui/src/server.rs`, `close-gui/web/` |
| Terminal UI and CLI | `docs/subsystems/cli-tui.md` | `close-cli/src/` |
| Close (Beta) orchestration | `docs/subsystems/close-mode.md` | `close-gui/src/close_ops.rs`, `items.rs` |
| Memory and context budget | `docs/subsystems/memory-context.md` | `close-core/src/context_budget.rs`, `compact_policy.rs`, `memory_store.rs` |
| Skills, hooks and self-evolution | `docs/subsystems/skills-hooks.md` | `close-core/src/skill.rs`, `hooks.rs`, `compiler.rs` |

## How to read a subsystem page

Each page follows the same shape: responsibility, data flow, contracts and
gates, then extension points. File paths are authoritative; if a page and the
code disagree, fix the page.
