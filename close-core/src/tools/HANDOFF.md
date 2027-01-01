# close-core/src/tools -- 91 built-in tools

One tool per file, implementing `crate::tool::Tool` (`spec()` + `run()`).

## What is here

- File/text: `read_file` `write_file` `edit_file` `multi_edit` (v3.0 series)
  `list_dir` `glob_files` `grep_files` `directory_tree` `delete_file`
- Execute: `run_shell` `cargo_exec` `python_exec` `smart_test`
- Smart search/read: `smart_read` `smart_grep` `smart_context` `smart_apply` `smart_patch`
- Web/browser: `web_search` `fetch_page` `browser` `screenshot` `show_image`
- Agent collaboration: `spawn_agent` `ask_user` `todo_write` `categorize_session`
- Version control: `git_status` `git_diff` `git_restore`
- Other: `calc` `json_query` `find_symbol` `find_references` `self_evolve` (dynamic tool host)
- Patching: `apply_patch` (FREEFORM patch, can rename/delete files, all-or-nothing)
- Context: `context_budget` `new_context_window` `context_checkpoint`
- Images: `generate_image`
- Workspace: `workspace_open` `workspace_act` `workspace_read`
- Advisor / skills / board: `consult_advisor` `use_skill` `view_task` (since v4.1.0 the system prompt lists the AVAILABLE SKILLS catalogue, and `close-core/src/skill_route.rs` automatically gives a use_skill hint or auto-loads the body based on user input, with a light hint once when skipped)
- Automation orchestration: `schedule_create` `schedule_list` `schedule_view` `schedule_edit` `get_goal` `create_goal` `update_goal` `team_task_create` `team_task_list` `team_task_get` `team_task_update` `workflow` `ralph`
- Terminal / code / deliverables: `terminal_open` `terminal_send` `terminal_read` `terminal_signal` `terminal_close` `terminal_list` `run_code` `present`
- Documents: `document_read` `document_create` `document_convert` `document_render` `document_recalculate`
- Session / workspace queries and background jobs: `session_search` `session_event_search` `session_trace` `session_event_trace` `session_event_read` `list_session` `list_workspace` `job_list` `job_output` `job_kill`
- Shared host surface (17 more, 78 model-visible in total): `recall` `memory_write` `memory_search` `memory_list` `memory_delete` `fork_agent` `delegate_external_agent` `close_plan` `close_dispatch` `close_status` `bg_start` `bg_read` `bg_append` `bg_stop` `bg_list` `lsp_bridge` `mcp_bridge`
- Child processes: `child_proc.rs` -- process groups + pipeline reads without join (**every tool that spawns relies on it**)
- `file_session.rs` -- read-before-write and CAS baseline (**every write tool relies on it**)

## How to use

New tool -> write `xxx.rs` -> add one line to `BUILTIN_TOOL_NAMES` and to
`register_builtins()` in `mod.rs` (the count is spelled out in the array type, so forgetting breaks the build).

## Notes when changing things here

1. Write-type tools must: `file_session::was_read` -> CAS check -> write -> `record_write`.
2. Tools that modify files must be added to `is_side_effecting()` in `agent/permissions.rs`, otherwise there is no undo.
3. The description text is sent on the wire by `tool_docs::wire_summary` as the **full first sentence** (no more hard 200-character cut, no more truncated fragments);
   keep the first sentence one complete English sentence, <=96 characters (the system prompt index / table / `tool_help` all rely on it);
   when `tool_help` exceeds 6500 characters, omit the whole line -- **never list only the tool name**.
4. Model-visible text is English only, no CJK (descriptions, parameter descriptions, error/hint text); UI/CLI i18n copy is also English now.
   Enforced by `close-core/tests/model_surface_english.rs`.

## Version and dependencies

- Version: unified across the workspace, sourced from `[workspace.package] version` in the root `Cargo.toml`,
  plus `CORE_VERSION` in `close-core/src/lib.rs` and `close-app/tauri.conf.json`.
  The three are bound together by the test `every_user_visible_version_source_agrees`; changing one requires changing all.
- Dependencies are all empty: real third-party binaries (Python / model weights) are not in the source package;
  they are declared in `build/runtime-manifest.toml` and fetched by the download scripts in `scripts/`.
  For actual versions and locations see `docs/DEPENDENCIES.md`.
- Build: `cargo build --workspace`; test: `cargo test --workspace` (must be all green).
