# Close Agent 5.2.1

Organization: **NullVektor**. Release date: 2026-12-30. This is a fast patch release for four reported model-settings and terminal-fold defects, plus two brief charter principles. The runtime loop logic, verification policy, sandbox defaults and prompt structure are otherwise unchanged. Local-first, offline-capable, platform-neutral; no cloud account, sync, or cloud-vendor specialization is added.

## 1. Saved model rename now persists (GUI model sheet)

Root cause: the edit sheet always submitted the profile's ORIGINAL name (`MODEL_EDIT_NAME`) in the save payload, so the display name typed by the user was discarded on every save. The backend keyed profiles by name and had no rename operation, and names that could not be saved had no visible error path.

Fix:
- `close-gui/web/app-chat.js`: the edit sheet now submits the trimmed display name from the form, and adds `rename_from: <old name>` whenever the name changed. `modelNameProblem()` validates before any request: empty (when editing), over 120 characters, or control characters produce a visible error toast and no request. A refused save from the backend is shown verbatim (never a fake success).
- `close-gui/src/server/settings.rs` (`api_profiles_post`): supports `rename_from`; replaces the profile in place (list order kept), moves `[model].active_profile`, `[advisor].profile` and session bindings to the new name, mirrors `[model]` from the renamed profile, and saves atomically. Refuses empty names (400 `missing_name`), over-long or control-character names (400 `invalid_name`), an unknown source profile (404 `unknown_profile`) and a name that already belongs to another profile (409 `name_conflict`), each with a message.
- `close-gui/src/db.rs`: `rename_profile_bindings()` re-points stored session bindings on rename.
- `close-gui/web/i18n-core.js`: English and Chinese strings for the three name errors.

Tests:
- `close-gui/web/tests/model_settings_stability.test.js` (node): the edit POST carries the new name plus `rename_from`; a fresh page with the persisted store renders the new name and no old name; an empty name sends nothing and shows a visible error; a conflict message is shown and the stored profiles are unchanged.
- `close-gui/tests/v521_profile_rename.rs`: rename persists to config.toml, the active pointer follows, the other profile and its context window are untouched, GET reports the new active name; empty/control/conflict names are refused with messages and leave the file unchanged.

## 2. Selection highlight stays stable (no twitch)

Root cause: two independent causes.
1. Stylesheet cascade: hover rules declared after the `.active` rules (equal specificity, later source order) and dark-theme hover rules (higher specificity) repainted a selected row's background to transparent / tint. Hovering or clicking an already-active row made its highlight disappear and reappear until the pointer left.
2. DOM rebuild: every `/api/profiles` response wiped `profile-manage-list.innerHTML` and rebuilt every row; clicking a row or a discovered-model chip replaced the node under the pointer, dropping its hover/active state and replaying transitions.

Fix:
- `close-gui/web/app-chat.js`: model rows are keyed by profile name and patched in place (`applyProfilesToManageList`, `makeProfileRow`, `updateProfileRow`); the active card is patched in place too; discovered-model chips are keyed by model id and selection flips `.selected` on the existing node (`renderDiscoveredModels`, `syncDiscoveredChipSelection`). Unchanged lists keep every DOM node.
- `close-gui/web/style.css`: appended hover overrides that exclude `.active` / `.selected` (`.profile-manage-row:hover:not(.active)`, `.row-item:hover:not(.active)`, `.model-chip-pick:hover:not(.selected)`, light and dark themes), and explicit `.active:hover` rules that keep the accent tint. No size, spacing or layout value changed.

Tests (`close-gui/web/tests/model_settings_stability.test.js`): moving the active class between two profiles keeps the same DOM node objects; the badge visibility follows; re-rendering an unchanged list touches nothing; a discovered chip keeps its node across selection clicks; the last hover background/colour rule for model rows, list rows and discovered chips excludes the selected state in both themes.

## 3. CLI context window is per profile / per model

Root cause:
1. `[model].context_window` (the legacy global slot) was not updated when a different profile became active (profile switch / GUI switch / CLI `models use`). A profile that leaves its own window unset therefore fell through to the previous model's explicit number.
2. The terminal worker builds its agent once. A live model switch changed only the provider id, so every model chosen afterwards kept the startup model's `context_window` and pressure thresholds.

Fix:
- `close-core/src/config/keys.rs`: `mirror_profile()` now mirrors `profile.context_window` into `[model].context_window` (`Some(window)` when the profile sets one, `None` when it leaves the window unset), so the shared fallback can never carry another model's value across a switch.
- `close-core/src/agent/builder.rs`: `Agent::set_context_window()` and `Agent::set_context_thresholds()`.
- `close-cli/src/tui/mod.rs`: `window_for_switch()` resolves the chosen profile's own window (or its model's known window when unset, 32k conservative default for an unknown model; legacy `user-model` keeps `[model]`; `[[providers]]` id uses the model table). `UserInput::Model` refreshes both the window and thresholds on the live agent after switching.

Tests:
- `close-core/src/config/v521_profile_window_tests.rs`: two profiles with different windows; editing profile A and reloading from disk leaves A at the new value and B at its original value; activating B resolves to B's own window; mirroring a profile without its own window clears the legacy slot and resolves by model name (never to A's number).
- `close-cli/src/tui/mod.rs` (`a_model_switch_uses_the_selected_profiles_own_context_window`): `window_for_switch` returns each profile's own window, falls back by model for an unset profile, produces a valid increasing threshold ladder, and matches `build_agent_config` for the starting model.

## 4. Terminal folds absorb the model's plan

Root cause: a `todo_write` plan was treated as an ordinary "other" tool call whose raw JSON payload was printed in the transcript; the bottom task-list panel (up to five rows) was always drawn while a plan existed, independent of the fold state; the folded activity summary had no plan count.

Fix:
- `close-cli/src/activity.rs`: `plan_items()` parses `items` / `todos`; `ActivityStats.plan_steps` records the latest plan length; the folded summary lists `Planned N steps` (singular `Planned 1 step`) as its own fragment instead of "other action"; a plan-only turn enters block mode so it is foldable.
- `close-cli/src/tui/render.rs`: folded blocks show only the summary line (no plan text); expanded blocks render a `Plan - N` section with checkbox/tick rows (the last `todo_write` in the run wins); raw `todo_write` JSON is never dumped by `push_tool`; the bottom plan summary strip stays one line, and the task-list panel is drawn only while the plan is expanded.
- `close-cli/src/tui/app.rs`: `toggle_receipts()` (Space, fold everything) also folds the plan back to its summary line; Enter / `toggle_plan()` expands it and it stays expanded.
- `close-core/data/tool-text.json`: `act.sum.plan`, `act.sum.plan.one` and `act.section.plan` strings in both language columns (the TUI summary is English).

Tests rewritten in place because they had encoded the reported bug as expected behaviour (listed here as required):
- `close-cli/src/tui/render.rs` `the_plan_strip_is_one_line_until_expanded`: was asserting that the checklist panel is visible while the plan is folded; now asserts the folded plan shows only `Plan 1/3` and hides both `Task list` and step text, and that expanding shows `Task list - 1/3 complete` with the steps.
- `close-cli/src/tui/render.rs` `a_long_plan_caps_the_strip_body_at_eight_rows`: was asserting the old expanded strip body; now asserts the folded plan lists no steps and the expanded panel is windowed (`1-5/15`, step 5 visible, step 15 not dumped).
- `close-cli/src/tui/render.rs` `the_todo_panel_puts_the_live_step_first_and_counts_completed`, `a_long_checklist_keeps_the_panel_height_and_says_where_you_are`, `scrolling_reaches_the_steps_the_window_hides`: set `plan_expanded = true` because the checklist panel is now the expanded detail; their ordering, windowing and scrolling assertions are unchanged.
New tests: `close-cli/src/tui/render.rs` `the_plan_folds_with_everything_and_stays_open_after_expanding`, `a_todo_plan_folds_into_the_summary_and_expands_into_its_own_section`.

## 5. Charter principles (Set A, `close-core/prompts/normal.md`)

Two brief principles were added (ASCII English, no forced verification, no "must", no vendor names; the prose was tightened so the charter stays inside the existing token budget at 5,151 characters, 8 shorter than 5.2.0):

- Interface contracts (in `## Tools`): "Names, arguments, and return shapes given by a task or file are the contract; match them, do not substitute your own format."
- Honest checks (in `## Evidence and finishing`): "When a check you run fails, inspect the implementation or your own assumption about the request first; never relax an assertion, weaken a test, or skip a check to get a pass, and report genuine failures with the real output."

Measurements from `prompt_charter_gate` (`dual_prompt_token_budget_hard_gate`):
- Set A system-only: 13,147 chars, est_close 3,756, c3 4,382.
- Set A fixed prefix CLI: 20,221 chars, est_close 5,777, c3 6,740.
- Set A fixed prefix GUI: 20,960 chars, est_close 5,988, c3 6,986 (limit 7,000).
- Set A GUI fixed + Set B Planner full prefix + task cap: 35,467 chars, c3 11,822 (limit 15,000).

Snapshot update: `close-core/tests/v110_prompt_pack.rs` `NEW_SNAPSHOT` = `0x5b3c_6dc0_e767_e430` (all three wires identical), re-recorded in the clean isolated environment used for 5.2.0. Previous 5.2.0 value: `0xfe50_8bff_ba67_abca`. `prompt_charter_gate` passes: pure ASCII, `verif` count 0, `must` count 0.

## 6. Version, scope and verification

- Version 5.2.1 across the workspace: all crate manifests, `Cargo.lock` workspace entries, `CORE_VERSION`, `close-app/tauri.conf.json`, `close-app/resources/build-info.json`, `close-app/resources/cli/install.json`, runtime manifest and runtime locks, SDK package metadata, `AGENT_ATLAS.md`, `docs/ARCHITECTURE.md`, `COMMIT.txt`, `README.md`.
- Targeted checks run for this patch (not a full workspace rerun): `close-core` config profile-window tests and the four prompt suites; `close-cli` TUI unit tests (146 passed); `close-gui` rename integration test; the full node web suite (74 passed, including 5 new model-settings stability tests).
- Not merged: the experimental sandbox branch remains separate; sandbox network defaults and tool-layer behaviour are unchanged in this patch.
