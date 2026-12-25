# Close Agent — Architecture

A local-first AI agent platform written in Rust. Single-binary desktop (Tauri) + CLI; no remote dependency unless a model endpoint is configured.

> **Version**: v4.4.0 (unified across all workspace crates)
> **Status**: every crate is at v4.4.0. This number is checked by
> `version_tests::architecture_doc_states_the_current_version` in
> `close-core/src/lib.rs`, so the document stays in sync with the code.

## Layers

```
L4  Interface adapters    close-cli · close-gui · close-app · close-app-server
L3  Core services         close-core (event · config · agent · memory · providers · sandbox · automation)
L2  Compile & safety      rustc cdylib pipeline · effect checker
L1  Microkernel           close-microkernel (IPC · capability · scheduler · syscall · platform)
L0  (compiled in)         std-only implementations for fs/process/network
```

The L1 / L2 split is preserved so that future versions can move to a process boundary without breaking the build. `close-microkernel`'s capability model is now **consumed at runtime** by `close-plugins`: WASM host functions are gated by `CapRights` (the microkernel capability bitmap). Other crates still run in-process.

## Principles

- **Mechanism / policy separation**: kernel only routes IPC, manages caps, and schedules tasks. All business logic lives in services / plugins.
- **Capability security**: every task holds an unforgeable capability table; delegation downgrades rights, never escalates.
- **Compiler as guardrail**: generated code (from `self_evolve`) must pass rustc + effect checking before loading.
- **Post-hoc rollback**: every change is journaled first; undo is one click. This is the contract — autonomy is enabled by rollback, not by prompts.

## UI density

A tool call is one 22 px line. Row density is specified for the reference window:

- **Reference window: 1400 × 900, conversation area ≈ 710 px → 33 tool rows on one
  screen.** A change that makes the transcript taller fails this requirement.
- 1280 × 720 (conversation area 564 px) shows 25 rows: the same row height on a
  shorter window, not a separate target.
- A 20 px row is not used: it needs smaller type and less vertical padding, and it
  would move the tool-card tokens that invariant I5 freezes.
- These numbers are checked by `close-gui/tests/v303_row_density.rs`.

## One model, one advisor (v3.0.5, B-16)

The executor model is **global**: the active `[[profiles]]` entry decides what every
conversation runs, and switching conversations changes neither the worker nor the advisor.
A session-bound profile column still exists in the database, but nothing reads it for
model resolution — a switch clears every binding so an older version cannot drag a
conversation back to a model the user has left.

The advisor has the same scope, and it must be a **different model**. Two shapes count as
a self-review and are refused with a visible "advisor equals executor, skipped" notice in the transcript:
the same profile, or a different profile that carries the same model id. Refusing is not
enough on its own — a turn that LOOKS reviewed but was not is worse than no review, so the
skip is an event the client renders, not a silent `None`.

## The task-list FAB is resident (v3.0.5, B-14)

`#todo-panel` is built at boot and is on screen whenever the user has not switched it off
(Settings → General, default **on**). The `ended` flag of a conversation means "no live
turn, stop auto-updating" — it is **not** part of the visibility decision, which is what
used to take the button away for good when a turn finished. The badge keeps the number of
open items after the turn, and the store is per conversation, so a reload restores the same
list. The switch is `[tools].todo_fab_enabled` (`close settings set todo-fab on|off`).

## Workspace crates

| Crate | Responsibility | Notes |
|-------|----------------|-------|
| `close-microkernel` | IPC, capabilities, scheduler, 12 syscalls, platform trait | Implemented; capability model consumed by `close-plugins` |
| `close-core` | Event bus, config, 84 registered built-in tools (61 built-in model-facing + capability-gated read_media; 18 host-surface; 79 model-visible in the shared registry), provider wires + gateways, ReAct/loop state machine, journal, skill store, kernel sandbox policy, permissions/project trust, automation (schedule/goal/team/workflow/webhook), memory store, session events, documents/office, credentials | Largest crate; tests: `cargo test -p close-core` |
| `close-cli` | `close` CLI (44 visible + 5 hidden subcommands), three-pane TUI (33 slash commands), `ask` automation flags, `serve`/`sdk`/`acp`/`web`, parity layer, shared tool surface | Tests: `cargo test -p close-cli` |
| `close-abi` | WASM plugin ABI v1: versioned export/import contract + semver compat | Implemented (W3) |
| `close-app-server` | Transport-neutral wire protocol 1.2 (messages, capabilities, errors, SSE/JSONL framing, serve daemon state) shared with GUI and `close serve` | Implemented |
| `close-mcp` | MCP client (stdio + SSE/streamable) + standalone `close-mcp` server + `close mcp serve`; tools as `mcp__<server>__<tool>` | Implemented (W1) |
| `close-lsp` | LSP client; `find_symbol`/`find_references` LSP-first with a 5 s text fallback | Implemented (W2) |
| `close-runtime` | Bootstrap: kernel → demo tasks → plugin load → health | Runtime wiring crate |
| `close-plugins` | wasmtime plugin host: real `Linker`/`Instance`/`call` + 5 capability-gated host functions; local plugin market/index, provenance and signatures | Implemented (W3) |
| `close-dist` | Build / packaging scripts | `DIST_VERSION` only; NSIS/DMG packaging lives in `close-app` and `scripts/` |
| `close-gui` | axum HTTP/SSE server, SQLite + FTS5 + session event log, runtime worker, embedded web client, MCP/extensions/services/memory/automation/session-log panels | Tests: `cargo test -p close-gui` |
| `close-app` | Tauri shell (window, installer, webview) | Implemented |
| `examples/hello_plugin` | Minimal plugin example | Workspace member |

## Agent & tools (close-core)

- **Provider-agnostic**: `ModelProvider` trait + `ProviderRegistry`. No model is built-in. Three native wires (OpenAI-compatible, Anthropic Messages, Gemini) plus user-declared `[[gateways]]` and local servers (Ollama, LM Studio, llama.cpp, vLLM, SGLang, LocalAI, MLX, Jan) go through one generic provider construction/credential/capability path; any endpoint or mock registers under an arbitrary id.
- **Tool registry**: built-in tools registered by `register_builtins` (see `BUILTIN_TOOL_NAMES`, 84 names; 61 built-in model-facing via `MODEL_EXPOSED_TOOLS`, with 4 legacy aliases and 19 retired implementations still callable (plus capability-gated `read_media`)). `FnTool` wraps closures. Execution is sync; async callers use `spawn_blocking`. The **shared runtime layer** (`close-gui/src/tool_surface.rs`) additionally registers the 18 host-surface tools (`HOST_SURFACE_TOOLS`): `recall` (FTS5 memory), long-term memory (`memory_write`/`memory_search`/`memory_list`/`memory_delete`), `fork_agent`/`delegate_external_agent`, the five `bg_start`/`bg_read`/`bg_append`/`bg_stop`/`bg_list` background-job tools, Close orchestration (`close_plan`/`close_dispatch`/`close_status`/`close_stop`), and the bridge examples `lsp_bridge`/`mcp_bridge` (T1-2); plus `mcp__<server>__<tool>` (W1) and `plugin__<id>` (W3). That makes `MODEL_VISIBLE_TOOLS_COUNT` = 61 + 18 = 79 model-visible tools in the shared registry. On the CLI surface (`tool_surface::RunSurface::Cli`) the GUI-only visualization/drawing/panel tools (`CLI_HIDDEN_TOOLS`) are withheld from the model unless `[tools] cli_gui_tools = "show"` overrides the gate. The GUI runtime, `close tools`/`close ask`, and the TUI worker all call the same registration function, so every front end exposes one tool surface. Every registered tool is injected into the manual (I4) and the generated tool docs.
- **ReAct loop**: `Agent::run(task)` drives provider ↔ tools, appending tool results to the conversation, bounded by `max_steps` and a `timeout`. Returns `AgentOutcome { answer, steps, tool_calls, duration_ms }`.

### The tool surface

The agent sees `MODEL_VISIBLE_TOOLS_COUNT` = 79 tools (61 built-in `MODEL_EXPOSED_TOOLS` + 18 `HOST_SURFACE_TOOLS`; CLI runs hide the GUI-only visualization tools); hidden built-ins remain callable via the alias table. New capabilities are added by:

1. **`self_evolve`** — generates + compiles + loads a new Rust tool at runtime. Persisted to `~/.close-code/tools/` and survives restarts.
2. **Workspace patch** — adding a tool to `close-core/src/tools/` and bumping `BUILTIN_TOOL_NAMES` is the developer flow.

The full table is in `close-core/manual.md` (the embedded manual, also exposed via `read_file("/manual")`).

## Compiler supervisor (L2)

`CompilerSupervisor` compiles generated Rust source to a cdylib via rustc, parses `--error-format=json` diagnostics into structured `CompileError`s, and drives a bounded auto-fix loop (`compile_and_fix`). Errors are formatted for feeding to a fixer model. This supervisor guards self-evolution.

## Skill store (self-evolution reuse)

`SkillStore` persists generated tools keyed by `blake3(name|description|schema)`. A `Skill` stores source, version, and compile artifact. `skill_key` gives content-addressed reuse: same contract → same key → cache hit → no recompilation.

## Microkernel

- **IPC**: `Chan` (MPSC SegQueue) with zero-copy `Message`; kernel-level `IpcRouter` maps `ChanId → Arc<Chan>`. Capacity enforcement uses a CAS-based `pending` counter to avoid the check-then-push race.
- **Capabilities**: `CapRights` bitmask, `CapTable` per task, `downgrade()` cannot escalate, `delegate()` transfers with reduced rights.
- **Scheduler**: 5 priority queues + worker threads; tasks move Ready → Running → Exited. `worker_loop` invokes the task's entry-point closure.
- **Syscalls** (12): cap create/destroy/delegate, chan create/send/recv, task spawn/exit, mem map/unmap, time, log. `task_spawn` is fully implemented.
- **Platform**: `Platform` trait exposing `fs / process / network / time / crypto / random`. `DefaultProcess` tracks child handles in a `Mutex<HashMap>` so `kill` / `wait` work; `DefaultNetwork::resolve` uses `ToSocketAddrs` for real DNS.

## Event bus

Topics follow `domain.entity.action`. Events are `Uuid`-addressed, carry opaque byte payloads, and are delivered to all subscribers of a topic. Publish is fire-and-forget; delivery is via flume unbounded channels.

## Config

Layered sources (file → env `CLOSE_CODE_*` → defaults) merged field-by-field. Supports `~` expansion, hot reload-ready via `ConfigSource` trait.

## Plugin manager

Loads `.wasm` modules via `wasmtime`. Directory `~/.close-code/plugins/` (sidecar `<id>.json` supplies `description`/`schema`). Modules are **instantiated and executed** through a real `Linker`/`Instance`/`call` path with five capability-gated host functions (`host_log`, `host_read_file`, `host_write_file`, `host_call_llm`, `host_register_tool`). Plugins register as `plugin__<id>` and are callable like built-ins. The ABI contract lives in `close-abi/`; design records live under `docs/adr/`.

## 4.0 runtime subsystems

- **Loop and turns**: the ReAct loop drives a turn/step state machine (`loop_state.rs`, `loop_log.rs`, `inbox.rs`) with durable checkpoints, followup/steer/inject inboxes, a bounded rolling concurrent tool pool (`tool_scheduler.rs`, `tool_pipeline.rs`), model-request retry policy (`llm_retry.rs`) and compaction engine (`compaction_engine.rs`).
- **Providers and credentials**: `providers/mod.rs` routes OpenAI-compatible, Anthropic and Gemini wires plus `gateway`; `credentials.rs` resolves `env:` / `keyring:` / `file:` references and `[[gateways]]` / profile `headers`; `thinking.rs` holds dialect detection.
- **Sandbox and permissions**: `sandbox_provider.rs` selects Seatbelt (macOS), bwrap→Landlock (Linux) or Windows ACL restricted token; `sandbox_policy.rs`, `permissions.rs`, `project_trust.rs`, `sandbox_escalation.rs`, `sandbox_ssh.rs` add per-call policy, presets, trust and remote confinement. `approval.rs` + `safety.rs` own the approval cards.
- **Automation and memory**: `automation/` (schedule_time, webhook, workflow) + `automation_tools.rs`; `memory_tools.rs` + `memory_store`; team/goal tools share durable state under the data root.
- **Sessions and events**: `close-gui/src/session_log.rs` owns the append-only `session_events` log, projection/checkpoints, replay/recover/fork; `close-gui/src/db.rs` keeps SQLite + FTS5.
- **Tools and deliverables**: 84 registered built-ins (61 built-in model-facing + capability-gated read_media; 18 host-surface; 79 model-visible in the GUI registry, 74 in the CLI) across files/search/execution/web/workspace/agent/automation/terminal/program/deliverable/documents/session/jobs; `deliverables.rs` + `present`; `document.rs`/`document_kit.rs`/`office.rs`.
- **Protocols**: `close-app-server` protocol 1.2 (TCP NDJSON + HTTP health, `serve.db` queue), stdio JSON-RPC SDK (`close sdk`), ACP (`close acp`), browser mode (`close web`).

### Module layout (4.1.0 split)

The former single-file modules in close-core are directories with a small mod.rs facade that keeps
every existing close_core::<module>::X path valid through explicit pub use re-exports. The
responsibilities live in child modules: agent/ (run_loop, builder, request, compaction,
checkpoint, context, wire, evidence, config, prompt, permissions, tools, media,
state, loop_guards), openai_provider/ (capabilities, errors, request, provider, stream),
config/ (schema, defaults, keys, windows, loading), compaction_engine/ (config,
session, prune, engine, errors), journal/ (session, snapshot, index, undo),
document_kit/ (model, zip, parse, generate, render, formula), sandbox/ (policy,
shell_screen, exec), update/ (manifest, state, service, install), safety/ (paths,
risk, readonly), thinking/ (registry, apply), plan_ledger/ (model, plan, store),
profile/ (bundles, compose, plugins, hmr), exec_policy/ (policy, tokenize, risk),
office/ (ooxml, odf, convert), intercept/ (judge, gate), tools/spawn_agent/
(context, isolation, pool, runner). close-gui/src/server.rs keeps its root file (asset
registry) with route modules in close-gui/src/server/; close-cli/src/main.rs keeps the clap
types and main, with command handlers in close-cli/src/cli/.

## Run

```bash
# tests
cargo test --workspace

# release build (see BUILD.md for the per-platform installer commands)
bash build.sh            # macOS / Linux
.\build.ps1              # Windows
# bundle output names carry the workspace version, e.g. Close-Agent-<ver>-Setup.exe / Close-Agent-<ver>-macOS-arm64.dmg
```

## Workspace invariants

| Invariant | Where it's enforced |
|---|---|
| Every workspace crate is at the root workspace version (4.4.0 at this release) | `Cargo.toml` files + `version_tests::architecture_doc_states_the_current_version` |
| `register_builtins` loads persisted self-evolved tools | `close-core/src/tools/mod.rs` `register_builtins` |
| Every file change is journaled before commit | `close-core/src/tools/` (`apply_patch`, `write_file`, `edit_file`, `delete_file`, ...) |
| `delete_file` always writes a manifest (uses the `untracked` bucket when no task) | `close-core/src/tools/delete_file.rs` |
| Native thinking auto-detection covers all major vendors | `close-core/src/openai_provider/capabilities.rs` `reasoning_capable()` |
| Auto mode only enables reasoning for native-API vendors | `close-core/src/openai_provider/capabilities.rs` `native_thinking_capable()` |
| 401 / 403 / 400 errors surface immediately | `close-core/src/agent/request.rs` `chat_stream_with_retry` |
| `find_symbol` / `find_references` prefer LSP and fall back to word-boundary text matching | `close-core/src/tools/grep_files.rs`, `close-lsp/` |
| Kernel sandbox is the default build on all three desktop platforms; missing backend fails closed | `close-core/src/sandbox_provider.rs`, `close-core/src/sandbox/policy.rs` |
| `git_diff` fallback uses a parenthesized boolean | `close-core/src/tools/git.rs` |

## Hard invariants (I1–I9)

These invariants must not be weakened. If a change conflicts with one of them, stop and report rather than quietly relaxing it.

| # | Invariant |
|---|---|
| I1 | **No new default confirmation/authorisation dialogs.** Zero-interruption is the core experience asset. |
| I2 | Every write is journaled first; deletes go to `<data>/close_trash/<task>/` (`~/.close-code/close_trash/<task>/` by default); one-click rollback must keep working. |
| I3 | `self_evolve` native cdylib loading from `~/.close-code/tools/` must not regress. |
| I4 | The tool manual must keep being injected directly into the system prompt. |
| I5 | Card/flow motion tokens and tool-card entrance animations must not change. |
| I6 | Session storage stays SQLite + FTS5. |
| I7 | Existing tests must never be deleted or skipped; counts only go up. |
| I8 | Existing tool signatures and output structures must not change (internal upgrades only). |
| I9 | macOS and Windows trees share crate code; platform-divergent files must be changed in **both** trees. |

Where each one is enforced:

| # | Enforced in | Note |
|---|---|---|
| I1 | `close-core/src/intercept/` (`Policy`), `close-core/src/approval.rs`, `close-core/src/fallback.rs` | A high-risk call waits in place; a judge timeout falls back to the deterministic table, never to a new card (`close-core/tests/v306_approval_fallback.rs`) |
| I2 | `close-core/src/journal/`, `close-core/src/paths.rs` | The invariant is "deletes are recoverable", not a literal directory: the trash root is `app.paths::trash_dir` = `<data>/close_trash/<task>/`. `paths.rs` owns every location; never hand-build one |
| I3 | `close-core/src/tools/self_evolve.rs` (`tools_dir()`), `close-core/src/skill.rs` | `CLOSE_CODE_HOME` moves the config root; `~/.close-code/tools/` is the default |
| I4 | `close-core/src/manual.rs`, `close-core/src/prompt_pack.rs`, `close-core/manual.md` | `{{TOOL_TABLE}}` is rendered from the registry at runtime |
| I5 | `close-gui/web/style.css` | Tokens live in the **last** `:root` block; an earlier block changes nothing |
| I6 | `close-gui/src/db.rs` | `message_fts` is an FTS5 virtual table; schema changes need a migration |
| I7 | the suite itself | `cargo test --workspace` is the gate; never `#[ignore]` a red test to ship |
| I8 | `close-core/src/tool.rs` + every `close-core/src/tools/*.rs` schema | Internal upgrades only; the model already learned the old shape |
| I9 | `close-core/src/platform.rs` and every `#[cfg]` site | `python3 scripts/platform-audit.py .` lists unguarded platform APIs |

## Version

The version is unified across the workspace. The single authority is `[workspace.package] version` in the root `Cargo.toml`. When it moves, these move with it in one change:

1. root `Cargo.toml` (`[workspace.package] version`);
2. `close-app/tauri.conf.json`;
3. `CORE_VERSION` in `close-core/src/lib.rs`;
4. `build/runtime-manifest.toml` — the `version` of the `close-cli` and `close-mcp` runtime entries;
5. `build/runtime-lock/*.json` — each target's `release` plus the `close-cli` / `close-mcp` resource versions (one lock per supported target);
6. the version header of `docs/ARCHITECTURE.md`.

`close-mcp`, `close-lsp` and `close-app-server` use `version.workspace = true` and follow automatically; `Cargo.lock` is updated by the build. `close-core/src/lib.rs::version_tests` enforces all six: `core_version_matches_crate_version`, `architecture_doc_states_the_current_version`, `every_user_visible_version_source_agrees` (which reads the manifest and every lock file), and `no_sibling_crate_is_left_on_an_old_version`.

Bump the version once, after parallel branches merge.

## Self-evolution

`self_evolve` flow: model writes a `fn run_body(input: &str) -> String` body → wrapped in the ABI template → compiled with rustc → loaded via libloading → registered for the session → if `persist=true`, saved to `~/.close-code/tools/{name}.{so|dll}` + source + manifest. On next startup, `register_builtins → load_persisted_tools` re-registers them.