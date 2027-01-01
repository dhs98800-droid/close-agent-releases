# close-core -- The kernel (the project's brain)

**Responsibilities**: the Agent ReAct loop, the tool registry and all built-in tools, model provider abstraction, configuration,
prompt and tool manual generation, thinking-effort dialects, journal rollback and safety policy.

> Parent guide: `../AGENT_ATLAS.md`  Engineering constraints: `../docs/ARCHITECTURE.md`

## Key files

| File | Content |
|---|---|
| `src/agent/` | ReAct main loop, cancellation semantics, retries and error handling (`mod.rs` + `run_loop` / `builder` / `request` / `prompt` / `permissions` / `tools` / `media` / `compaction` / `checkpoint` / `context` / `evidence` / `wire` / `config` / `state` / `loop_guards`) |
| `src/tool.rs` | `Tool` trait, `ToolRegistry`, `FnTool`, `register_builtins` |
| `src/tools/` | Tool implementations: `BUILTIN_TOOL_NAMES` registers 91 names (51 top-level files + `spawn_agent/`; see `src/tools/README.md`) |
| `src/prompts.rs` / `src/manual.rs` / `src/tool_docs.rs` | System prompt assembly, tool manual injection, automatic tool documentation generation |
| `src/thinking/` / `src/probe.rs` | Per-vendor thinking-effort dialect matrix (`registry` / `apply`), endpoint probing and host rule priority |
| `src/openai_provider/` / `src/provider.rs` / `src/providers/` | Provider implementations (`capabilities` / `errors` / `request` / `provider` / `stream`), protocol selection (`ApiWire`) and registration |
| `src/approval.rs` / `src/confirm.rs` / `src/fallback.rs` | In-place waiting for high-risk calls, impact assessment, timeout fallback table |
| `src/journal/` / `src/safety/` / `src/path_policy.rs` | Pre-write journal (`session` / `snapshot` / `index` / `undo`), safety policy (`paths` / `risk` / `readonly`), path allowlist |
| `src/session_kernel.rs` | Session-level kernel state |
| `src/compiler.rs` / `src/skill.rs` / `src/dynamic_tool.rs` | self_evolve: rustc compilation, diagnostic parsing, skill cache, dynamic loading |
| `src/tokenizer.rs` | In-house token estimator |
| `src/config/` / `src/event.rs` / `src/process_registry.rs` | Layered configuration (`schema` / `defaults` / `keys` / `windows` / `loading`), event bus, cross-session cancellation registry |
| `manual.md` | Manual template injected into the prompt (`{{TOOL_TABLE}}` is filled from the registry) |
| `tests/` | Hard gates such as `prompt_budget`, journal isolation/interruption, tool surface audit |

## No-go zones

- Do not change existing tools' signatures or output shape (internal upgrades only).
- Do not delete or skip tests.
- After changing prompts, mind the `tests/prompt_budget.rs` cap (system prompt < 16000 characters).

## Verify

```bash
cargo test -p close-core
cargo test --workspace
```
