# AGENT ATLAS — Repository Map and Responsibilities

This is the entry map for agents and reviewers working on Close Agent 5.3.1. It describes the tree that actually exists; `scripts/map-check.py` checks the top-level directory list, the workspace crate table, the registered tool table and every backticked repository path in this file.

Find things in this order: top-level directory table, workspace crates, core module index, tool registry, UI/CLI surfaces, protocol/storage, tests and change constraints.

## 1. Top-level directories

| Directory | Responsibility | Notes |
|---|---|---|
| `.github/` | CI and release workflows | `build.sh` / `build.ps1` are the single packaging entry points; workflows run tests and static gates |
| `benchmarks/` | Capability and performance benchmarks | `benchmarks/run.py`, `benchmarks/budgets.json`, `benchmarks/support/harness.py` |
| `build/` | Dependency manifest and target matrix | `build/targets.toml`, `build/runtime-manifest.toml`, `build/runtime-lock/` |
| `close-abi/` | WASM plugin ABI v1 | `close-abi/src/lib.rs` holds `ABI_VERSION` |
| `close-app/` | Tauri shell, bundling and staged resources | `close-app/tauri.conf.json`, `close-app/build.rs`, `close-app/capabilities/` |
| `close-app-server/` | Shared app-server wire protocol | `close-app-server/src/protocol.rs`; independent of the core |
| `close-cli/` | `close` command, headless modes and TUI | `close-cli/src/main.rs`, `close-cli/src/cli`, `close-cli/src/tui` |
| `close-core/` | Kernel: loop, tools, providers, safety, journal, context | see §3 and §4 |
| `close-dist/` | Distribution version constant | `close-dist/src/lib.rs` |
| `close-gui/` | Local HTTP service and embedded frontend | `close-gui/src/server.rs`, `close-gui/src/runtime.rs`, `close-gui/web/` |
| `close-lsp/` | LSP client with text fallback | `close-lsp/src/lib.rs`; disable with `CLOSE_LSP=0` |
| `close-mcp/` | MCP client and server | `close-mcp/src/client.rs`, `close-mcp/src/server.rs`; names use `mcp__<server>__<tool>` |
| `close-microkernel/` | L1 microkernel | `close-microkernel/src/kernel/`, `close-microkernel/src/capability/`, `close-microkernel/src/scheduler/`, `close-microkernel/src/syscall/` |
| `close-plugins/` | wasmtime plugin host and signing | `close-plugins/src/host.rs`, `close-plugins/src/manager.rs`, `close-plugins/src/sign.rs` |
| `close-runtime/` | Assembles kernel + plugin manager into a runtime | `close-runtime/src/runtime.rs` |
| `docs/` | Public architecture and usage documentation | see §7 |
| `evals/` | Offline evaluation tasks, fixtures and scenarios | `evals/tasks/`, `evals/fixtures/`, `evals/scenarios/` |
| `examples/` | Minimal WASM plugin example | `examples/hello_plugin/` (workspace member) |
| `novel/` | Non-technical short story | Not built, not shipped as documentation |
| `scripts/` | Packaging, resource fetching and static gates | see §7 |
| `sdk/` | Lightweight TypeScript and Python SDKs | `sdk/ts/src/`, `sdk/python/src/close_sdk/` |
| `skills/` | Skill packs shipped with the tree | Contracts in `close-core/src/skill_pack.rs` and `docs/SKILLS.md` |
| `tests/` | Real-UI acceptance harness | `tests/ui/run_acceptance.sh` |
| `tools/` | Self-extracting packaging helper | `tools/sfx` stays outside the workspace on purpose |

## 2. Workspace crates

<!-- map:crates -->
| Directory | Package | Responsibility | Evidence |
|---|---|---|---|
| close-microkernel | close-microkernel | Tasks, capabilities, IPC, scheduler, syscalls, platform layer | `close-microkernel/src/lib.rs` |
| close-abi | close-abi | Plugin ABI v1 contract | `close-abi/src/lib.rs` |
| close-app-server | close-app-server | App-server wire protocol and handshake | `close-app-server/src/protocol.rs` |
| close-core | close-core | Kernel and agent loop | §3 |
| close-mcp | close-mcp | MCP client and server | `close-mcp/src/lib.rs` |
| close-lsp | close-lsp | LSP client | `close-lsp/src/lib.rs` |
| close-runtime | close-runtime | Runtime assembly | `close-runtime/src/lib.rs` |
| close-cli | close-cli | CLI, headless and TUI | `close-cli/src/main.rs` |
| close-gui | close-gui | Local service and embedded frontend | `close-gui/src/lib.rs` |
| close-app | close-app | Tauri shell and bundling | `close-app/tauri.conf.json` |
| close-plugins | close-plugins | wasmtime host and ed25519 signatures | `close-plugins/src/lib.rs` |
| close-dist | close-dist | Distribution version constant | `close-dist/src/lib.rs` |
| examples/hello_plugin | hello_plugin | Minimal WASM plugin example | `examples/hello_plugin/src/lib.rs` |
<!-- /map:crates -->

## 3. close-core module index

The kernel is split into focused files and directories. The complete current top-level index (relative to `close-core/src/`):

- Files: `advisor.rs`, `app_server_bridge.rs`, `approval.rs`, `ast_scan.rs`, `atelier.rs`, `audit.rs`, `capability.rs`, `categorize.rs`, `compact_policy.rs`, `compiler.rs`, `confirm.rs`, `connect_test.rs`, `context_budget.rs`, `context_manager.rs`, `credentials.rs`, `deliverables.rs`, `document.rs`, `dynamic_tool.rs`, `ecosystem.rs`, `endpoint.rs`, `event.rs`, `external_agent.rs`, `fallback.rs`, `hardware.rs`, `history_reduction.rs`, `hooks.rs`, `hooks_compat.rs`, `hooks_runtime.rs`, `inbox.rs`, `integrations.rs`, `jobs.rs`, `launcher.rs`, `lib.rs`, `llm_retry.rs`, `loop_guard.rs`, `loop_log.rs`, `loop_state.rs`, `manual.rs`, `media.rs`, `memory_store.rs`, `memory_tools.rs`, `narration.rs`, `net.rs`, `output_truncate.rs`, `path_policy.rs`, `paths.rs`, `permission_rules.rs`, `permissions.rs`, `platform.rs`, `plugin_manifest.rs`, `probe.rs`, `process_registry.rs`, `project_trust.rs`, `prompt_pack.rs`, `prompts.rs`, `provider.rs`, `provider_error.rs`, `repair.rs`, `repo_map.rs`, `runtime_locator.rs`, `sandbox_escalation.rs`, `sandbox_landlock.rs`, `sandbox_policy.rs`, `sandbox_provider.rs`, `sandbox_seatbelt.rs`, `sandbox_ssh.rs`, `sandbox_status.rs`, `sandbox_windows.rs`, `secrets.rs`, `services.rs`, `session_kernel.rs`, `session_query.rs`, `skill.rs`, `skill_pack.rs`, `skill_route.rs`, `sounds.rs`, `strategy.rs`, `subagent_pool.rs`, `task_ledger.rs`, `terminal.rs`, `token_meter.rs`, `tokenizer.rs`, `tool.rs`, `tool_ctx.rs`, `tool_docs.rs`, `tool_gate.rs`, `tool_guidance.rs`, `tool_pipeline.rs`, `tool_scheduler.rs`, `tool_search.rs`, `tool_surface.rs`, `tool_text.rs`, `tool_timeout.rs`, `turn_clock.rs`, `turn_outcome.rs`, `unified_exec.rs`, `util.rs`, `vendor_presets.rs`, `vendors.rs`, `verdict.rs`, `verify.rs`, `workspace.rs`, `worktree.rs`
- Directories: `agent`, `automation`, `bin`, `compaction_engine`, `config`, `document_kit`, `exec_policy`, `intercept`, `journal`, `office`, `plan_ledger`, `profile`, `providers`, `safety`, `sandbox`, `thinking`, `tools`, `update`

Key subsystems:

- **Agent loop and turn state**: `close-core/src/agent/run_loop.rs` (ReAct loop), `close-core/src/agent/mod.rs` (types, prompt blocks), `close-core/src/agent/media.rs` (image/media bridge), `close-core/src/agent/prompt.rs` (prompt assembly), `close-core/src/agent/tools.rs` (wire surface), `close-core/src/agent/config.rs`, `close-core/src/turn_clock.rs`, `close-core/src/turn_outcome.rs`, `close-core/src/loop_guard.rs`, `close-core/src/loop_state.rs`, `close-core/src/strategy.rs`.
- **Providers and thinking**: `close-core/src/provider.rs`, `close-core/src/provider_error.rs`, `close-core/src/providers/mod.rs`, native provider files under `close-core/src/providers/`, `close-core/src/providers/discovery.rs`, `close-core/src/thinking/`, `close-core/src/vendors.rs`, `close-core/src/vendor_presets.rs`, `close-core/src/endpoint.rs`, `close-core/src/probe.rs`, `close-core/src/capability.rs`.
- **Prompts**: `close-core/prompts/normal.md` (Set A single charter) and `close-core/prompts/atelier/` (Set B `core.md` + per-role cards), `close-core/manual.md`, `close-core/src/atelier_prompts.rs` (Set B assembly and `PromptMode`), `close-core/src/prompts.rs`, `close-core/src/prompt_pack.rs`, `close-core/src/tool_docs.rs`, `close-core/src/tool_search.rs`.
- **Tools**: `close-core/src/tool.rs`, `close-core/src/tool_surface.rs`, `close-core/src/tool_guidance.rs`, `close-core/src/tool_pipeline.rs`, `close-core/src/tool_scheduler.rs`, `close-core/src/tool_gate.rs`, `close-core/src/tools/`.
- **Atelier (formal local autonomy/orchestration mode, P0–P5)**: `close-core/src/atelier.rs` (contracts, hash-chained ledger, deterministic acceptance gate, witnesses, landing), `close-cli/src/super_agent.rs` (`close super` driver and role prompts), `close-gui/src/server/atelier.rs` + `close-gui/web/close-missions.js` (read-only mission workspace opened from the sidebar **Atelier** entry), `docs/ATELIER.md`. The legacy Close conversation mode is disabled in the GUI (hidden entry, no Close list tab, rail gated off); `close close` and `close item` remain CLI compatibility shims.
- **Context and compaction**: `close-core/src/context_budget.rs`, `close-core/src/context_manager.rs`, `close-core/src/compaction_engine/`, `close-core/src/token_meter.rs`, `close-core/src/output_truncate.rs`, `close-core/src/history_reduction.rs`.
- **Safety and policy**: `close-core/src/safety/`, `close-core/src/sandbox/`, `close-core/src/sandbox_provider.rs`, `close-core/src/sandbox_policy.rs`, `close-core/src/sandbox_landlock.rs`, `close-core/src/sandbox_seatbelt.rs`, `close-core/src/sandbox_windows.rs`, `close-core/src/sandbox_escalation.rs`, `close-core/src/approval.rs`, `close-core/src/confirm.rs`, `close-core/src/intercept/`, `close-core/src/permissions.rs`, `close-core/src/path_policy.rs`, `close-core/src/project_trust.rs`.
- **Journal, sessions and memory**: `close-core/src/journal/`, `close-core/src/session_kernel.rs`, `close-core/src/session_query.rs`, `close-core/src/memory_store.rs`, `close-core/src/memory_tools.rs`, `close-core/src/plan_ledger/`, `close-core/src/task_ledger.rs`, `close-core/src/hooks.rs`, `close-core/src/hooks_runtime.rs`.
- **Model narration**: `close-core/src/narration.rs` (`[SAY]` extraction, sanitizing, anti-spam guard, unmapped-event invitations), wired in `close-core/src/agent/run_loop.rs`, `close-gui/src/runtime.rs` and `close-gui/web/activity.js`.
- **Documents, media and workspace**: `close-core/src/document.rs`, `close-core/src/document_kit/`, `close-core/src/office/`, `close-core/src/media.rs`, `close-core/src/workspace.rs`, `close-core/src/deliverables.rs`, `close-core/src/terminal.rs`, `close-core/src/jobs.rs`.
- **Automation and skills**: `close-core/src/automation/`, `close-core/src/skill.rs`, `close-core/src/skill_pack.rs`, `close-core/src/skill_route.rs`.
- **Updates and configuration**: `close-core/src/update/`, `close-core/src/config/`, `close-core/src/profile/`.

## 4. Model-visible tool surface and registered tools

The model sees **86 tools** in the GUI (68 exposed built-ins + 18 host-surface tools); CLI/TUI runs hide the 7 GUI-only visualization tools (`present`, `generate_image`, `show_image`, `workspace_open`, `workspace_act`, `workspace_read`, `screenshot`) unless `[tools] cli_gui_tools = "show"`. There are **91 registered built-in names**: 68 exposed, 23 hidden (4 legacy aliases are re-routed, 19 retired implementations remain callable). `read_media` is capability-gated and injected only when the active model declares audio/video input.

<!-- map:tool-surface exposed=68 hidden=23 aliased=4 retired=19 registered=91 host=18 visible=86 -->

<!-- map:tools -->
| Source file | Registered tool names |
|---|---|
| apply_patch.rs | apply_patch |
| automation_tools.rs | schedule_create schedule_list schedule_view schedule_edit get_goal create_goal update_goal team_task_create team_task_list team_task_get team_task_update workflow ralph |
| ask_user.rs | ask_user |
| browser.rs | browser |
| calc.rs | calc |
| cargo_exec.rs | cargo_exec |
| categorize_session.rs | categorize_session |
| consult_advisor.rs | consult_advisor |
| context_window.rs | context_budget context_checkpoint new_context_window |
| delete_file.rs | delete_file |
| directory_tree.rs | directory_tree |
| document.rs | document_read document_create document_convert document_render document_recalculate |
| edit_file.rs | edit_file |
| fetch_page.rs | fetch_page |
| generate_image.rs | generate_image |
| git.rs | git_status git_diff git_restore |
| glob_files.rs | glob_files |
| grep_files.rs | grep_files find_symbol find_references |
| job_tools.rs | job_list job_output job_kill |
| json_query.rs | json_query |
| list_dir.rs | list_dir |
| mcp_invoke.rs | mcp_invoke |
| multi_edit.rs | multi_edit |
| present.rs | present |
| ptc.rs | run_code |
| python_exec.rs | python_exec |
| read_file.rs | read_file |
| read_media.rs | read_media |
| run_shell.rs | run_shell |
| screenshot.rs | screenshot |
| self_evolve.rs | self_evolve |
| session_query.rs | session_search session_event_search session_trace session_event_trace session_event_read list_session list_workspace |
| show_image.rs | show_image |
| smart_apply.rs | smart_apply smart_read smart_grep |
| smart_context.rs | smart_context |
| smart_patch.rs | smart_patch |
| smart_test.rs | smart_test |
| spawn_agent/ | spawn_agent |
| subagent_control.rs | list_agents send_message wait_agent interrupt_agent |
| terminal.rs | terminal_open terminal_send terminal_read terminal_signal terminal_close terminal_list |
| todo_write.rs | todo_write |
| tool_help.rs | tool_help |
| use_skill.rs | use_skill |
| view_task.rs | view_task |
| web_search.rs | web_search |
| workspace.rs | workspace_open workspace_act workspace_read |
| worktree_tools.rs | enter_worktree exit_worktree |
| write_file.rs | write_file |
<!-- /map:tools -->

## 5. CLI and GUI surfaces

- CLI sources: `acp_server.rs`, `activity.rs`, `app_client.rs`, `automation_cli.rs`, `cli`, `close_local.rs`, `completions.rs`, `doctor.rs`, `eco.rs`, `eval.rs`, `headless.rs`, `i18n.rs`, `jsonrpc.rs`, `lib.rs`, `log_sink.rs`, `main.rs`, `parity.rs`, `schema.rs`, `sdk_server.rs`, `serve_cmd.rs`, `shared.rs`, `style.rs`, `super_agent.rs`, `term_probe.rs`, `tool_row.rs`, `tui` (`activity_util.rs` inside), `web_cmd.rs`.
- GUI sources: `automation.rs`, `boot.rs`, `close_ops.rs`, `db.rs`, `drop_import.rs`, `dto.rs`, `eco_api.rs`, `events.rs`, `export.rs`, `failure.rs`, `items.rs`, `jobs.rs`, `lib.rs`, `logging.rs`, `main.rs`, `outcome_history.rs`, `process_alive.rs`, `quota.rs`, `runtime.rs`, `server`, `server.rs`, `session_log.rs`, `session_provider.rs`, `state.rs`, `tool_surface.rs`, `workspace.rs`.
- Embedded frontend lives in `close-gui/web/`; `close-gui/src/server.rs` serves it and `close-gui/src/events.rs` carries SSE events. The activity-block slice `close-gui/web/activity.js` owns folded live summaries, persistent expand (`close.trace-fold.v1`), narration notes, unmapped-frame logging and the incremental thinking-stream fade.
- TUI shares the same tool registry through `close-cli/src/shared.rs`. CLI and GUI show the same session/tool rows and use Windows-style shortcut names.

## 6. Protocol, storage and packaging

- App-server protocol: `close-app-server/src/protocol.rs`, `close-app-server/src/command.rs`, `close-app-server/src/event.rs`.
- Storage: `close-gui/src/db.rs` (SQLite + FTS5), `close-gui/src/state.rs`, `close-gui/src/session_log.rs`.
- Packaging: `build.sh`, `build.ps1`, `scripts/package-source.sh`, `scripts/verify-source-package.py`, `scripts/build-macos-dmg.sh`, `scripts/package-macos-app-zip.sh`, `scripts/build-cross-cli.sh` (Linux/Windows `close` executables via cargo-zigbuild + zig cc).
- Release configuration: `docs/release-format.toml`, `.github/workflows/release.yml`; authoritative repository is `dhs98800-droid/close-agent-releases`.

## 7. Documentation and gates

Public documentation lives under `docs/`; `docs/README.md` is the index. Static gates: `scripts/platform-audit.py`, `scripts/doc-claims.py`, `scripts/map-check.py`, `scripts/local-only-audit.py`, `scripts/english-only-check.py`, `scripts/workflow-audit.py`, `scripts/brand-check.py`, `scripts/check-release-config.py`, `scripts/generate-runtime-lock.py`.

## 8. Tests as contracts

- `close-core/tests/prompt_budget.rs`, `close-core/tests/v110_prompt_pack.rs`, `close-core/tests/model_surface_english.rs`, `close-core/tests/prompt_parity.rs` pin prompt size, snapshots, English-only model surface and termination grammar.
- `close-core/tests/v450_vision_guidance.rs` pins truthful image attachment and visible wrong-tool guidance.
- `close-core/tests/v430_tool_surface_gate.rs`, `close-core/tests/v306_tool_surface.rs`, `close-core/tests/tool_surface_audit.rs` pin the tool surface and hidden-tool rules.
- `close-cli/tests/g07_tool_surface_parity.rs` and `close-gui/tests/g07_shared_tool_surface.rs` pin GUI/CLI tool parity.
- `close-core/tests/v110_apply_patch.rs`, `close-core/tests/v402_multimodal_contract.rs`, `close-core/tests/v440_release_config.rs` pin patch, media and release contracts.
- `close-core/tests/v500_update_all_platforms.rs` pins the executable update kind and exact → OS-family → generic platform resolution; `close-core/tests/v500_narration.rs` and `close-gui/tests/v500_narration.rs` pin `[SAY]` narration; `close-cli/tests/v500_cli_close.rs` pins the GUI-free legacy Close CLI compatibility shim; `close-cli/tests/v500_super.rs` pins the Atelier loop and crash resume; `close-cli/tests/v511_cli_parity.rs` pins the CLI Atelier parity surface (mission new/DAG/deliverables/approve/show); `close-cli/tests/v500_tui_fold.rs` pins CLI fold summaries.

## 9. Change constraints

- Do not touch user data under `~/.close-code`; tests isolate with `CLOSE_CODE_DATA_DIR` and `CLOSE_CODE_HOME`.
- Version lives in the workspace manifests, `close-core/src/lib.rs`, `close-app/tauri.conf.json`, `build/runtime-manifest.toml`, `build/runtime-lock/` and `COMMIT.txt`.
- A single source file stays at or below 10,000 lines. Tests are not deleted and never marked ignored to pass.
- The tree stays local-first, platform-neutral and free of cloud-account or vendor-specific coupling; source packages carry no personal paths, emails, build output or non-English public docs.
