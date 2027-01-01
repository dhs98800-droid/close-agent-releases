# P4 -- CLI parity comparison table (2026-12-11)

Criterion: for every single thing the GUI can do, the CLI must have a corresponding verb, and every row has an integration test name.

**2026-12-17 4.0.2 review**: the rows whose right column used to say "--" are now covered by integration tests such as `close-cli/tests/v300_cli_parity.rs`,
`v311_cli_p1.rs`, `v312_cli_p2.rs`, `v32_sandbox_cli.rs`, `v32_eco_cli.rs`, `v306_update_e2e.rs`
(see the right column below); the GUI's fork entry is now provided by "fork session" in the session log drawer
(`close-gui/web/session-log.js`); the sidebar row menu does not offer fork separately.

| Capability | GUI entry | CLI verb | Integration tests |
|---|---|---|---|
| Session list | Sidebar | `close session list` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain`, `v312_cli_p2` |
| New session | New task | `close session new` | `v311_cli_p1::session_fork_and_revert_accept_the_printed_8_char_id`, `v312_cli_p2` |
| Rename | Inline rename | `close session rename` | `v300_cli_parity::rename_rejects_an_unknown_session_instead_of_pretending`, `v312_cli_p2::session_rename_rejects_blank_and_archive_checks_existence_not_title` |
| Pin | "..." menu | `close session pin` | `v300_cli_parity::session_verbs_reject_an_id_that_does_not_exist` |
| Archive | "..." menu (the "Archive" item added in R14-F) | `close session archive` | `v312_cli_p2::session_rename_rejects_blank_and_archive_checks_existence_not_title` |
| Delete | "..." menu | `close session delete` | `v300_cli_parity::session_verbs_reject_an_id_that_does_not_exist` |
| Branch fork | Session log drawer "fork session" (`session-log.js`) | `close session fork` | `v311_cli_p1::session_fork_and_revert_accept_the_printed_8_char_id`, `v32_session_events_cli` |
| Search | Search box | `close session search` | `v312_g08_search_cli`, `v312_g08_probe_cli` |
| Background jobs | Top bar Jobs | `close jobs` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain` |
| Changes / deliverables | Top bar "Deliverables N" | `close changes` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain`, `v312_cli_p2::undo_accepts_a_unique_short_task_id_and_changes_clears_undoable` |
| File browsing | Workbench Files (read-only tree) | `close files` | `v300_cli_parity::files_cat_rejects_a_missing_file`, `the_previously_untested_verbs_either_answer_or_explain` |
| Tool list | Settings Tools | `close tools` | `g07_tool_surface_parity`, `style_contract::tools_uses_prompt_blocks_and_all_shows_more` |
| Models | Settings Models | `close models` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain`, `style_contract` |
| Permission rules | Settings Security | `close allowlist` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain` |
| Skills | -- | `close skill` | `v312_cli_p2::skill_validate_*` |
| Plan | Plan bar | `close plan` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain` |
| MCP | Settings | `close mcp` | `v32_eco_cli`, `v312_cli_p2::mcp_list_exits_non_zero_when_a_server_fails` |
| Usage | Top bar/Settings | `close usage` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain`, `style_contract` |
| Update | Update chip | `close update` | `v306_update_e2e`, `v312_cli_p2::update_install_*` |
| Undo | Audit card | `close undo` | `v300_cli_parity::undo_rejects_an_unknown_task`, `v312_cli_p2::undo_task_json_flag_prints_json_failure` |
| Sandbox tier | Settings Security | `close sandbox` | `v32_sandbox_cli` |
| Task board | -- | `close tasks` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain` |

## 3.1 Scope (explicitly not done this round; do not treat as complete)

- **Workbench file tree "send to model"**: the 3.0 file tree is read-only (`close-gui/web/workspace.js:7`
  describes itself as read-only; there is no action button in `#ws-files-list`). Inserting a file reference into the conversation
  is **3.1 scope**, not implemented this round, and no entry that would make it look sendable is left in the interface.
- **GUI archive / fork entries**: archive was added this round (session row menu); fork is still 3.1 scope,
  and the table above marks it "GUI does not support"; both the backend `POST /api/sessions/{id}/fork` and the CLI
  `close session fork` exist; what is missing is only an action on a history entry.

## How to verify

- CLI verbs: `grep -oE 'name = "[a-z][a-z-]*"' close-cli/src/main.rs`, confirm each one exists.
- GUI entries: element ids in `close-gui/web/index.html` (`#settings-btn`, `#jobs-chip`, `#changes-chip`, etc.).
- Test names: function names in `close-cli/src/parity.rs`; "--" means there is no corresponding test.

## Known gaps (item by item against the criterion, 2026-12-17 review)

- Triggerable: all CLI verbs are present.
- Observable: `close <verb>` output is readable; `v300_cli_parity` requires non-empty output for every verb, and must state the reason on failure.
- Failable: covers failure paths such as `session show/delete/archive/fork/pin/rename`, `files cat`, `undo`,
  `settings set`, `skill validate`, `mcp list` (see `v300_cli_parity`, `v312_cli_p2`).
- Deferred (GUI side): the sidebar session row menu does not offer fork separately (the drawer already has an entry); the workbench file tree is still read-only browsing,
  "send to model" is not done (`workspace.js` has no such action, and there is no misleading entry in the interface).
