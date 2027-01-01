# close-core/src/tools -- 91 registered tools (tools the model can call)

One file per tool (a few files register multiple names, e.g. `git.rs`). All implement
`close_core::tool::Tool`, are registered by `register_builtins()` in `close-core/src/tool.rs`,
and are **automatically** injected into the tool manual and system prompt (hard constraint I4). To add a tool: add a file here +
update `BUILTIN_TOOL_NAMES`; **do not hand-edit any tool list document**.

Model-visible text is always English, no CJK (descriptions, parameter descriptions, errors and hints); the first sentence of every description is one complete English
sentence (<=96 characters), and the system prompt index, tool table, wire summary and `tool_help` all keep the full first sentence -- when truncating, the whole line is omitted,
never leaving just the tool name (`close-core/tests/model_surface_english.rs` enforces this).

The model does not see everything: `MODEL_EXPOSED_TOOLS` exposes only one entry point per capability; the rest are still registered and still usable.
When an old transcript calls an old name, only names whose "parameter shape can really be converted" land on the exposed tool via `TOOL_ALIASES`
(currently 4: `edit_file` / `multi_edit` / `smart_read` / `smart_grep`);
the other 19 are listed in `ALIAS_RETIRED` and each runs its own implementation -- renaming without changing parameters would give a successful but wrong answer,
which is worse than an error.

## Categories at a glance

| Category | Files |
|---|---|
| Read / explore | `read_file.rs`, `read_media.rs` (capability-gated, injected only when the model declares video/audio), `list_dir.rs`, `glob_files.rs`, `grep_files.rs` (includes `find_symbol` / `find_references`, LSP first), `directory_tree.rs` |
| Write / modify | `apply_patch.rs`, `write_file.rs`, `edit_file.rs`, `multi_edit.rs`, `smart_apply.rs` (includes `smart_read` / `smart_grep`), `smart_patch.rs`, `delete_file.rs` (moves to trash) |
| Execute | `run_shell.rs`, `cargo_exec.rs`, `python_exec.rs`, `smart_test.rs` |
| Web / browser | `fetch_page.rs`, `web_search.rs`, `browser.rs`, `screenshot.rs`, `show_image.rs` |
| Context / helpers | `context_window.rs`, `smart_context.rs`, `json_query.rs`, `calc.rs`, `todo_write.rs`, `categorize_session.rs`, `file_session.rs`, `tool_help.rs` |
| Collaboration / extension | `spawn_agent.rs`, `self_evolve.rs`, `ask_user.rs`, `git.rs`, `consult_advisor.rs`, `use_skill.rs`, `view_task.rs`, `generate_image.rs` |
| Workspace | `workspace.rs` (`workspace_open` / `workspace_act` / `workspace_read`) |

The full "file -> tool name" mapping is in `AGENT_ATLAS.md` section 5, and is reconciled against
`BUILTIN_TOOL_NAMES` by `scripts/map-check.py`.

## Notes

- Every write-type tool must **journal first, then write to disk**. Deletion is recoverable; the location is decided by
  `close-core/src/paths.rs` (`close_trash/<task>/` under the data root), do not build the path yourself in a tool.
- `screenshot` only accepts the `path:` of an existing file (screen capture has been disabled).
- Tools registered extra at runtime (`recall`, `plugin__<id>`, `mcp__<server>__<tool>`) are registered by
  `close-gui` in `close-gui/src/runtime.rs`, not in this folder.
