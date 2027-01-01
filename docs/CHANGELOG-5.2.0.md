# Close Agent 5.2.0

Organization: **NullVektor**. Release date: 2026-12-29. This release lands the reviewed dual-charter prompt set (Set A normal loop and Set B Atelier) and removes runtime and prompt-level forced-verification dogma. Local-first, offline-capable, platform-neutral; no cloud account, sync, or cloud-vendor specialization is added.

## 1. Final prompt sources written into the repository

Prompt bodies were copied byte-for-byte from the reviewed final prompt directory at write time; SHA-256 and character counts below are measured on the files actually stored in this tree.

| Repository path | Final source | Chars | Bytes | SHA-256 |
|---|---|---:|---:|---|
| `close-core/prompts/normal.md` | prompts/normal.md | 5159 | 5159 | `b92972a42a3f0ade3c2b86035837e669d84d70129cb96e0aa32ff4c83c5644dd` |
| `close-core/prompts/atelier/core.md` | prompts/atelier/core.md | 4993 | 4993 | `daada527446cdb68fe0ec5a947c5d2562961e1c3732cf24b2223bfd4a0237a0f` |
| `close-core/prompts/atelier/planner.md` | prompts/atelier/planner.md | 1833 | 1833 | `78e8443e00b8b33244fe425bd15f480f3de81949d2067c36df1ed4306192d34b` |
| `close-core/prompts/atelier/artisan.md` | prompts/atelier/artisan.md | 1313 | 1313 | `2a636d961482fa59387536f6db07e961e3105f43c83d96c10582e754f0b8659a` |
| `close-core/prompts/atelier/inspector.md` | prompts/atelier/inspector.md | 1031 | 1031 | `50ed4473186e3ddaf802118da46bbdde08ad4d7829240d134a67c49eda116f0f` |
| `close-core/prompts/atelier/clerk.md` | prompts/atelier/clerk.md | 369 | 369 | `addea995299684efa22d49249bde1523a1a611358324b5fc8685419cf1aa3132` |
| `close-core/manual.md` | .research/manual-proposed-final.md | 515 | 515 | `e9e78a1f6c13254d879f0f10e29a6aefe26449de1b2ef83683a79139748fc6d9` |

- Set A single source: `close-core/prompts/normal.md` (`prompt_pack::NORMAL_PROMPT`). The three per-wire contract files were deleted; wire API selection no longer changes prompt prose.
- Set B files: `close-core/prompts/atelier/core.md` plus exactly one of `planner.md`, `artisan.md`, `inspector.md`, `clerk.md` per role session. No role session ever receives all four cards, and Set B never concatenates Set A text or passes through `build_system_prompt_for_wire`.
- Manual: `close-core/manual.md` replaced with the compact English tool-facts template (`{{TOOL_TABLE}}` placeholder kept; the `read -> apply_patch -> run -> verify` workflow line removed).

## 2. Deleted and retired verification / process dogma

- Wire contracts and prompt pack: deleted `the three legacy per-wire contract markdown files` and their `Verification and Evidence`, `Stop only when verified`, `Finish only when verified`, and `read-act-verify` sections; removed `WireFamily`, `family_for`, `prompt_for_wire` and the seven-section assertion. `REQUIRED_SECTIONS` now lists the charter title plus its five real sections and requires each exactly once, in order, with non-empty body.
- System prompt assembly (`agent/prompt.rs`): `build_system_prompt_for_wire` now emits Set A charter + `HIGH_RISK_TABLE` + system directories line + compact manual + three UI/context fact lines, then optional advisory `AGENTS.md` (capped 1,500 chars), project memory (capped 800 chars), and installed skill index. Removed standalone `DONE_CONTRACT` duplication (kept verbatim inside `normal.md`), version header line, `QUALITY:` line, and `repo_map` resident tail.
- Deleted prompt constants (`agent/mod.rs`): `THINK_FIRST_PROMPT`, `ACT_FIRST_PROMPT`, `HARD_CONSTRAINT_PROMPT`, `CRAFT_LOOP_PROMPT`, `TODO_DISCIPLINE_PROMPT`, `ADVISOR_PROMPT`, `TOKEN_ECONOMY_PROMPT`, `TOOL_CHOICE_PROMPT`, `TOOL_FLOW_PROMPT`, and `APPROVAL_INVARIANT_PROMPT` (Self-discipline high-risk self-audit). Advisor semantics live in `consult_advisor` tool description; `with_advisor` no longer appends prompt text. GUI no longer appends `CRAFT_LOOP_PROMPT` on build-like inputs.
- `DEFAULT_SYSTEM_PROMPT` and sentinel routing: replaced the old goal/permission/"Done means verify" string with a short sentinel. `AgentConfig.prompt_mode` (`PromptMode::Normal` by default, `PromptMode::Atelier(AtelierRole)` for Atelier roles) drives `Agent::new`: Normal sentinel expands to Set A; Atelier sentinel expands to Set B core + that role's card, so Artisan/Clerk sessions can never be silently swapped back to Set A. Caller-supplied non-default `system_prompt` values are respected.
- P29 / P30 build verification fields and gates:
  - Deleted `AgentConfig.build_task` and `AgentConfig.build_verify_threshold` fields, `AgentConfig` defaults for them, `config::build_verify_threshold` and its `agent::build_verify_threshold` re-export, `Agent::set_build_task`, and all call sites in GUI runtime, GUI jobs, and CLI TUI.
  - Deleted in `run_loop.rs`: `needs_verify` gate ("The artifact has not been verified at runtime yet"), `task_wants_tests` keyword sniffing and its `tests_unwritten` / `tests_unrun` test-creation and test-run nudges, and the backing counters `wrote_once`, `last_write_step`, `last_verify_step`, `verified_count`, `tests_run`. `zero_tool_impl` (anti-plan-only nudge on zero-tool implementation turns) and `looks_like_implementation` / `is_build_task` pure input classifiers are retained; they carry no verification obligation.
  - Retained: post-failure attribution guidance after a test command actually fails (ordinary error feedback), approval gate receipts (`[user denied]`, `[approval timed out]`, `[cancelled]`, `[no approval UI]`), sandbox/intercept high-risk mechanical enforcement, and `HIGH_RISK_TABLE` verbatim.
- `turn_outcome.rs` `classify` (L3): removed the `!evidence.has_verification()` downgrade of `Done` to `NeedsInput` and removed `NO_EVIDENCE_REASON` / `missing_verification()` ("Wrote files but did not verify them; should I run a check..."). Unrecovered tool failure still blocks a false `Done`; `Blocked` still requires a stated blocker note; truncation handling is unchanged. Evidence is still recorded verbatim for UI and audit. The three-argument signature is kept for source compatibility.
- `compaction.rs` `may_settle_on_evidence` (L2): dropped the `has_verification` parameter and requirement. A second consecutive non-empty tool-free reply (idle_rounds >= 2, not truncated, no unrecovered failure, not a zero-tool implementation restatement) may settle without a verification command; a tool-free text reply is no longer nudged until NoProgress solely because it ran no check. Idle nudge copy is neutral.
- `plan_ledger` / `todo_write` (L4):
  - `Plan::apply` stores model-supplied statuses verbatim (including new items arriving completed or completed after a failed command). Unknown status strings are still refused by `todo_write` so typos cannot silently rewind a step.
  - Removed `Err(Refused)` on structural edits without a `reason`; structural deltas and provided reasons are still recorded in the change log for audit. Removed `REFUSED completions` output and `completion_rejected` change entries; `ApplyReport.rejected` is retained (always empty) for source compatibility.
  - `progress` counts `status == Completed`; removed `a tick needs evidence` and refusal-count lines and the `evidenced` suffix from progress text.
  - Removed per-turn `<plan-ledger>` `Role::System` message injection from `run_loop` and deleted `wire::inject_plan_block` and `plan_ledger::prompt_block_for`. Ledger JSON persistence for the user UI panel is unchanged.
- Atelier prompts and kernel:
  - New `close-core/src/atelier_prompts.rs` exports the five Set B constants, `AtelierRole`, `PromptMode`, `build_atelier_system_prompt` (core + single role card + `HIGH_RISK_TABLE` + system directories line), and `bound_role_task`.
  - `super_agent.rs` user task payloads now start with plain ASCII frame tags `ATELIER FRAME` / `ATELIER FORGE` / `ATELIER PROVE` / `ATELIER LAND` and keep `Contract {id}: {title}` near the top, so existing loopback mock routing and log filters work without edits. Static role prose moved out of user tasks (it now lives once in the system prompt). Removed legacy lines `do not claim a result you did not verify`, `Report the verified result...`, and repeated rule/JSON prose.
  - User task hard character caps (`opts.task`): Planner 5,800, Artisan 6,800, Inspector 8,500, Clerk 9,800. Context excerpts are placed last with a 1,800-character excerpt budget and bounded truncation keeps header, deliverable and acceptance fields intact; `bound_role_task` is the hard cap backstop with an explicit truncation marker.
  - `planner_schema()` and `inspector_schema()` fields unchanged; `structured_instruction` appended once by `headless`. Atelier `max_idle_rounds` is 2 so non-JSON tool-free text converges promptly.
  - Kernel `atelier.rs` repair prompt: removed `re-run the acceptance checks before finishing`, replaced with the fact that the kernel runs acceptance checks after the turn. `validate_contracts` adds bounded planner input constraints (`prompt` <= 2,400 chars, checks <= 6, check command <= 300 chars) reported via normal plan-feedback retry.
- Third prompt surface and MCP instructions in system text:
  - Legacy conversation orchestrator compatibility (FINAL-SPEC §0.3 conservative option B): removed `CLOSE_PROMPT` and `[Close protocol]` from all normal `chat` sessions and from every Atelier role; kept the legacy `close_plan`/`close_dispatch` compatibility contract only for pre-existing `session_kind == "close"` CLI compatibility sessions so `close close` / `close item` legacy commands keep working. GUI `legacyCloseEnabled` stays `false` and `PromptMode::Atelier` can never receive it.
  - Moved MCP server `instructions` out of system prompt: system receives only `resource_servers_prompt_section()` (server names and resource tool names). Server instructions are attached as escaped `<untrusted-mcp-metadata>` data on user-turn context, never `Role::System`.
- Four runtime context-window error messages in `agent/wire.rs` and `run_loop.rs` translated from Chinese to English (preserving real token/window numbers and the fact that no over-window request was sent).

## 3. Tool descriptions, wire parity, parameters and exposure

- Four-element English descriptions (`summary` <= 96 chars + when to use + not for / alternative + returns/side effects) applied to `read_file`, `grep_files`, `list_dir`, `apply_patch`, `write_file`, `run_shell`, `ask_user`, `tool_help`, `todo_write`, `present` and `consult_advisor`. All are pure ASCII, complete sentences, <= 380 characters and within word budgets (`apply_patch` <= 80 words, others <= 60 words). `apply_patch` keeps its FREEFORM / NOT JSON / MOVES contract facts.
- `wire_summary` fix (`tool_docs.rs`): four-element tools now send their full four-sentence contract on the wire (previously only sentence 1 was sent, dropping use-when / not-for / returns); non-contract tools still send their complete first sentence (never truncated to a bare name, never ending in `...`). Cap budget `WIRE_SUMMARY_MAX_CHARS = 400`.
- Cross-wire parity (the chat-completions provider module, and the other two provider modules): all three now use `wire_summary(&t.name, &t.description)` and `compact_schema(&t.parameters)` (the other two then run `sanitize_schema`). `sanitize_schema` whitelist gained `minimum`, `maximum`, `minItems`, `maxItems` and boolean `additionalProperties`.
- Parameter schema fixes:
  - `apply_patch.patch` description shortened to a complete sentence under 96 characters containing both `*** Begin Patch` and `*** End Patch` intact (previously cut at `*** End...` by `compact_schema`).
  - `todo_write` `required` changed from `["task_id", "items"]` to `["items"]` (runtime already resolves the task id); `task_id`/`reason`/`items` descriptions made concise and accurate.
  - `list_dir` `required` changed from `["dir"]` to `[]` (tool already defaults to cwd).
  - `grep_files.query` and `include`, `read_file.keyword`, `run_shell.timeout`/`sandbox_permissions`/`justification`, `present.files`, `consult_advisor.context` parameter descriptions shortened to complete sentences within the 96-char top-level budget so none of the resident tools suffer `...` mid-sentence truncation in `compact_schema`. `compact_schema` algorithm itself and existing error guidance mechanism are unchanged; no tool was removed from `MODEL_EXPOSED_TOOLS` or registration.
- Dynamic tool exposure (`CORE_WIRE_TOOLS` + `base_tools`): `CORE_WIRE_TOOLS` is now the 8 shared T0 tools. `select_wire_specs` takes `base_tools: &[&str]`. Normal resident base = T0 8 + `todo_write` (+ `present` where visible); Atelier Planner base = read-only 4 + `tool_help`, Artisan = T0 8, Inspector = 4 read + `run_shell` + `tool_help`, Clerk = empty resident base. All other exposed tools remain discoverable via the manual index and `tool_help` and stay on the wire once loaded or called (`loaded_tools`). Tool counts (84 registered / 61 exposed built-in / 18 host / 79 shared visible) are unchanged and match `AGENT_ATLAS.md`.
- Tool index header (`tool_docs::INDEX_HEADER`): replaced the outdated "Only tool_help carries a schema" line (false once T0 tools are resident) with the accurate statement that tools on the wire carry schemas and `tool_help` loads further schemas onto the wire for the session. Existing error guidance mechanism preserved.

## 4. Tests and assertions changed (no test deleted, no #[ignore] added)

See section 6 for the final verified counts. All prompt-text and B-class verification-gate expectation changes follow FINAL-SPEC §4.5: original test functions are kept and rewritten in place (or renamed with explicit old-to-new mapping below) with equally strict assertions on the new contract; non-prompt non-verification assertions are untouched.

## 5. Version bump

Bumped to 5.2.0 across workspace and crate `Cargo.toml` files, `Cargo.lock`, `CORE_VERSION`, `close-app/tauri.conf.json`, `build/runtime-manifest.toml`, `build/runtime-lock/*.json`, `COMMIT.txt`, `AGENT_ATLAS.md`, `README.md`, `docs/README.md`, `docs/ARCHITECTURE.md`, Python and TS SDK manifests, and added this `docs/CHANGELOG-5.2.0.md`.

## 6. Verification record

(Final workspace test, static gate, source-package verify, packaged QA and install numbers are recorded in the delivery copy and appended after the final run.)

## 7. Security backlog intentionally NOT changed in this release (per owner direction)

- Sandbox default network egress policy was deliberately left unchanged (default user sandbox posture and existing test/workflow expectations preserved). Known gap: command-name network screening (`NETWORK_PROGRAMS`) blocks tools such as curl/wget/ssh in non-danger tiers, but interpreters (`python -c` with sockets/urllib/http) and `git push/fetch/clone` can still open external connections outside Seatbelt/Landlock network rules.
- Recommended next-version work: capability-probed kernel network isolation for non-danger sandboxes (default deny external egress, allow loopback, external egress via runtime approval prompt, fail-closed when kernel sandbox unavailable) plus a regression test showing an unapproved outbound listener receives zero connections. Command-string screening is defense-in-depth only, not a substitute for kernel enforcement.


## 8. Final runtime de-nudging and output-limit loop fixes

These changes keep model-facing context limited to the two charters, tool contracts, and real tool results. They do not change UI layout, transcript ordering, or sandbox network defaults.

- Removed untagged runtime nudge injections from `run_loop.rs` while keeping internal counters, session-state journal lines, and logs:
  - `loop_guard` `[loop]` user reminders are no longer pushed into model messages; repetition is still recorded in session state and `tracing` logs.
  - `Search saturated: ...` user reminders are no longer injected; query history reset and logs remain.
  - `NoProgressGuard` `RoundAction::Hint` text is logged only; the hard `Settle` anti-spin bound remains.
  - `StrategyLedger` `Verdict::Switch` instructions are logged only; dead-end tracking and the `Exhausted` hard stop remain.
- Removed keyword-triggered skill routing injections from the agent loop: neither the initial `Skill routing` `<system-reminder>` / auto-loaded skill body nor the later `missed_skill_reminder` `<system-reminder>` is pushed into conversation messages. The skill catalog stays in the system prompt index and `use_skill` remains available for the model to choose on its own judgment. Pure helpers in `skill_route.rs` are unchanged.
- Fixed the `finish_reason = length` empty-content continuation spin:
  - When a reply is cut by the output token limit with non-empty reasoning but empty visible text and no tool calls, its preserved reasoning trace (last 8,000 characters) is written into non-empty assistant message `content` so every wire template sees the prior progress on the next request. Empty assistant bubbles are never pushed.
  - Replaced the `Continue EXACTLY where it stopped` reminder with a direct-action instruction: produce the result now by immediately calling a tool to write or edit code, or by giving a concise answer, without repeating long reasoning. Partial non-empty truncations also get a concise direct-output continuation prompt.
  - Added a circuit breaker for consecutive empty-content `length` cutoffs in the same turn: after 2 consecutive occurrences, the 3rd request downshifts `reasoning_effort` to `Low` and sends a stronger immediate-action prompt; if 3 consecutive empty-content `length` cutoffs still occur, auto-continuation stops visibly with `TRUNCATED_ANSWER_NOTE` and an explicit English explanation. Non-empty truncations keep the existing 4-continuation cap.

### In-place test assertion rewrites for these behaviors (test names and counts preserved)

- `v306_loop_guard.rs`: `a_read_loop_is_named_with_its_count_and_the_turn_keeps_going`, `a_repeated_search_with_identical_output_is_named` now assert no `[loop]` user message is injected while session-state loop lines and repeat counts are still recorded.
- `v306_loop_e2e.rs`: `six_identical_reads_are_reported_to_the_model_and_to_session_state` now asserts no request body carries `[loop]` or `Search saturated` messages while tool calls run and session state records the loop.
- `v410_skill_routing.rs`: `catalog_and_routing_hint_reach_the_model_and_chinese_input_matches`, `auto_mode_loads_the_matching_skill_body`, `hint_mode_sends_one_light_reminder_when_the_model_skips_the_skill` now assert the skill catalog remains in the system index while zero routing reminders, auto-loaded bodies, or skip nudges are injected into conversation messages.
- New `close-core/tests/v520_empty_length_circuit.rs` (3 tests) covers reasoning preservation and recovery via a real `write_file` call, reasoning-effort downshift on the 3rd request, the 3-cutoff circuit breaker, and non-injection on an English prompt containing `word`.


## 9. GUI streaming reasoning anti-flash fix (release-blocking UI defect)

Reported during 5.2.0 verification: the expanded chain-of-thought panel faded in naturally at first, then flickered continuously as new reasoning deltas arrived.

- Root cause (`close-gui/web/app-sessions.js`, `thinkApplyStaged`): prefix reuse compared whole top-level block `textContent` signatures. A growing paragraph or list changed its signature on every delta, so from `keep = 0` the entire `<p>` or `<ul>` was removed and re-appended with `.stream-fade.ref-fade`, replaying `opacity: 0 -> .7` across all visible text several times per second.
- Fix (web JS only; no CSS layout change, no transcript order change, no TUI change):
  - Matching top-level nodes stay mounted at their original position with unchanged `class`/`style`; their inner content is synchronized in place (`textContent` updates on text nodes, recursive child sync on matching child elements, inserts/removes only for unmatched children).
  - Fade classes (`stream-fade` + `ref-fade`) are added only once to genuinely new top-level blocks. No `height`/`max-height` transition is used.
  - Final flush and reduced-motion renders still produce a clean static document with zero fade classes.
- Verification: new `close-gui/web/tests/think_no_flash.test.js` streams 50 mock deltas and asserts node identity preservation, zero `removeChild` of the growing paragraph, zero fade-class re-additions, exact streamed text, and 50 stable `<li>` items across deltas. Full web suite: `node --test close-gui/web/tests/*.test.js` passes 65/65 with zero changes to existing test assertions.

## 10. Prompt bloat and interpreter sandbox audit (assessed for 5.2.0 scope)

- Long-reasoning wording audit: zero occurrences of `think carefully`, `think step by step`, `thoroughly`, `analyze carefully`, `consider all edge cases`, `step by step`, `think deeply`, `reason carefully`, or `deliberate` in `close-core/prompts/` or `close-core/src/agent/prompt.rs`. Charter files and the `NORMAL_PROMPT` snapshot hash are unchanged.
- First-request system prompt composition (measured on real captured wire request, 12,674 characters in the isolated test environment):
  - Set A charter (`normal.md`) + high-risk table + mode boundary: 6,008 characters.
  - System directories line: 170 characters.
  - Built-in manual prose outside the tool index: about 875 characters (including banner).
  - Manual `## 1. Tool index` (all registry tools listed with one-line summaries): **5,109 characters (40.3% of system prompt)**.
  - `AVAILABLE SKILLS` catalog index: about 512 characters.
- Decision on shrinking the tool index in 5.2.0: **deferred to the next version** to avoid invalidating an already-running LTO release link and full test pass. Total Set A + resident tool schema budget already passes comfortably (`max_bpe` about 5.2K vs `<7000` limit). Concrete next-version candidate: render the resident/manual index as bare tool names grouped by availability plus one line pointing to `tool_help` (saves roughly 4 KB of system prompt without losing reachability, since `tool_help` returns full descriptions and schemas).
- `--sandbox workspace` rejecting absolute `python3.11` paths (e.g. version-suffixed interpreter binaries outside the allowlisted interpreter names): **sandbox default policy intentionally unchanged in 5.2.0** (per release decision to keep sandbox behavior stable). Recorded as a next-version safety/compatibility follow-up together with the sandbox network policy item in section 7: review interpreter binary resolution so standard system interpreter invocations resolve to the approved executable rather than tripping path-based policy on symlink/versioned paths.

## 11. GUI Atelier main-stage workspace entry fix

Reported during final pre-install check: clicking New task -> Atelier opened only the side drawer while the main stage stayed on the generic "Hi, I'm Close Agent" empty greeting, making it indistinguishable from a normal chat.

- `close-missions.js` now switches the main stage itself into an explicit Atelier workspace view (`#atelier-stage`): prominent `Atelier` hero (`Hi, I'm Atelier` / `localized, localized Atelier`, localized via `atelier.stage.*` keys in both `en` and `zh`), workshop subtitle, new-mission card with truthful `close super` launch guidance, and a live mission ledger list fetched from `/api/atelier/missions`. The generic `#empty-state-a` greeting is hidden while the Atelier view is active.
- `CloseMissions.open()` activates the main-stage Atelier view and still opens the mission ledger drawer (existing `isOpen()` contracts preserved); scoped CSS keeps `#stage` and the 560px drawer side-by-side with no overlap at widths >= 1100px.
- Added a `New` button in the Atelier panel header (`#atelier-panel-new`): clicking it closes the drawer and shows the full-width main-stage Atelier new-mission view with focused goal composer (Atelier placeholder). Main-stage action buttons mirror the same behavior.
- Normal entry points (`#new-chat-option`, sidebar chat `selectSession`, `newSession`, `#send-btn`, and the Atelier `Back to normal chat` button) exit the Atelier view and restore the exact prior visibility, title, brand and placeholder state. Because the HTTP Atelier API is read-only (`GET /api/atelier/*`), the UI never fakes a backend mission-creation call.
- No Rust files changed; CLI binary sha256 remains `1312544b0958a462900b317956860aa7d2a7983bf43aa9e095b0d8062f1c8423`.
- Verification: new `close-gui/web/tests/atelier_stage_entry.test.js` (4 tests) clicks the real `#new-task-menu` Atelier option, sidebar `data-entry="atelier"` entry, `#atelier-panel-new` and `#new-chat-option` buttons against shipped `index.html` markup. `node --test close-gui/web/tests/*.test.js` passes 69/69. Targeted `close-gui` Rust tests (i18n locales, `v511_atelier_mode`, `v300_frontend_split`, `v312_close_mode_deep`, static assets, style/stream contracts) all pass with zero Rust edits.
