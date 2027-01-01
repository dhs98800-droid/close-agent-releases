# UX-GAP -- why this build is less usable than App Server / the reference product

**Scope.** Eight concrete areas, each with primary-source evidence: an App Server file:line
and a file:line in this repository. No benchmark numbers are claimed. The verdict is
one of three: **worth adopting**, **not applicable** (App Server's answer does not fit a
local-first GUI), **have it but it is done poorly** (we have the surface, the behaviour is weak).

**Reference.** App Server source snapshot at `~/Desktop/develop/_ref/app-server` (the snapshot
carries no version tag; line numbers are from that tree and will drift upstream).
The reference product is used only as the visual/IA reference in section 3, never as an API claim.

---

## 1. First-run onboarding and empty state

- **App Server**: a dedicated onboarding flow, not a chat box with a placeholder. The
  welcome header has its own layout stage so the logo's motion never shifts the
  choices below it -- `app-server-rs/tui/src/onboarding/welcome.rs:1`; the steps
  (sign-in, directory trust, provider setup) are a screen machine --
  `app-server-rs/tui/src/onboarding/onboarding_screen.rs`.
- **Ours**: the empty stage plus four suggestion chips --
  `close-gui/web/index.html:224` (`#empty-state-a`) and `:297` (`#welcome-tail`).
  There is no first-run step that proves the endpoint works before the user types.
- **Verdict: have it but it is done poorly.** The chips give a next action, but a new user with a
  misconfigured endpoint only finds out after the first send.
- **Backlog**: a three-step first run (endpoint -> model -> one read-only test turn).

## 2. Task/session model (single session vs item)

- **App Server**: a flat thread store -- `ThreadManager` at
  `app-server-rs/core/src/thread_manager.rs:390`, `list_thread_ids` at `:1374`,
  `resume_thread_with_history` at `:1769`. Threads can be resumed and listed, but
  there is no durable object above a thread that owns a goal and a brief.
- **Ours**: sessions live in SQLite -- `close-gui/src/db.rs:247` (`sessions`).
  1.4.0 adds the missing layer: `items`/`item_tasks` in
  `close-gui/src/items.rs:205` (dispatch) and `:315` (settle). An item survives its
  tasks; a task is one session.
- **Verdict: worth adopting.** Without the upper layer every multi-session job is
  "remember which window was doing what".

## 3. Sidebar information architecture

- **App Server**: not applicable -- the TUI is one chat column
  (`app-server-rs/tui/src/app.rs:1672`, `render_chat_widget_frame`); session switching is
  a keymap modal (`app-server-rs/tui/src/keymap.rs:2294`).
- **Ours**: the sidebar is now a table of entries with availability predicates --
  `close-gui/web/sidebar-ia.js:33` (Close) and `:41` (Space), rendered into
  `close-gui/web/index.html:169`. The Local/Cloud scope lives at `:173` and Cloud is
  disabled with an explicit "not supported" note.
- **Verdict: not applicable (App Server), adopt the reference product's IA.** The rule we kept is the one
  that matters: entries without a backend are absent, not greyed.

## 4. Progress and review

- **App Server**: review is a first-class task with its own prompt --
  `app-server-rs/core/src/tasks/review.rs:118` sets
  `base_instructions = REVIEW_PROMPT`; there is a separate
  `app-server-rs/core/src/guardian_review.rs`.
- **Ours**: the advisor can review MID-TURN
  (`close-core/src/advisor.rs:258`, `consult`), but a finished task's result was
  never checked. 1.4.0 adds one post-result review
  (`close-gui/src/items.rs:426`, `review_answer`) whose verdict is appended to the
  brief; no advisor means the brief records "not reviewed", never a pass.
- **Verdict: worth adopting -> done.**

## 5. Permission and interruption

- **App Server**: approvals are a policy. Sub-agents are forced to
  `AskForApproval::Never` -- `app-server-rs/core/src/app-server_delegate.rs:67-76`; the default
  policy in tests is `OnRequest` -- `app-server-rs/core/src/safety_tests.rs:38`.
- **Ours**: zero-interruption is a hard invariant (`docs/ARCHITECTURE.md`, I1). Approval
  cards exist but are not the default path; 1.4.0 surfaces only the DECISION
  (approval / either-or question) in the Close capsule, never process logs.
- **Verdict: not applicable.** Copying App Server's prompt-per-command policy would violate I1.

## 6. Long-conversation degradation

- **App Server**: auto-compaction asks the model for a summary --
  `app-server-rs/core/src/compact.rs:124` (`run_inline_auto_compact_task`, using
  `SUMMARIZATION_PROMPT`), and a manual path at `:157`. History is replaced by a
  structured summary, not truncated.
- **Ours**: at 97% context the 1.4.0 build produced a MECHANICAL summary (first
  line of each message, capped at 800 chars). 4.0.0 replaced the main path:
  `close-gui/src/runtime.rs` now calls `Agent::summarize` (LLM-generated,
  structured summary prompt) for chained compaction with the mechanical text
  only as fallback; `close-core/src/compaction_engine.rs` (`ProviderSummarizer`
  + `ResilientSummarizer`) backs the GUI `/compact` path and labels which
  summarizer ran; the kernel loop keeps the deterministic checkpoint as the
  no-provider fallback and accepts model-written checkpoints via
  `context_checkpoint` / `model_checkpoint_text`.
- **Verdict: filled in (4.0.0)** -- model-generated compaction with typed
  replacement history and explicit deterministic fallback.

## 7. Shortcuts

- **App Server**: bindings are data, separate from actions
  (`app-server-rs/tui/src/keymap.rs:2294`: `new_task` = `n`; `:2064`:
  `ctrl+n` = move down). Overlaps are resolved by the keymap, not by each widget.
- **Ours**: one name per key, on both platforms. Ctrl+Enter sends in the
  composer (the only send binding; there is no second, platform-specific one),
  Alt+Enter inserts a newline in the terminal composer, and Esc closes the
  topmost overlay. The 1.4.0 sidebar digit shortcuts were deleted in 1.5.0 and
  nothing binds them today -- the sidebar's only key is Esc.
- **Verdict: worth adopting (adapted) -> done.**

## 8. Error recoverability

- **App Server**: errors are typed (`App ServerErr` / `App ServerErrorDetails`, used at
  `app-server-rs/core/src/compact.rs:205` and `:255`), so an aborted turn is
  distinguishable from a failure and callers choose the recovery.
- **Ours**: the runtime distinguishes `failed` / `cancelled` in status events
  (`close-gui/src/runtime.rs`), the provider error classifier
  (`close-core/src/provider_error.rs`) maps retryable / non-retryable / overflow
  to three explicit next steps, and the UI has `softFail` + a retry banner.
- **Verdict: partially filled in (4.0.0/4.0.2)** -- provider failures carry one typed
  outcome + next action and failed turns can be retried; a single unified
  recovery component for every panel remains deferred (a broad UI redesign, not
  a source-package placeholder).

---

## The 3 things landed in this version (1.4.0)

1. **Sidebar information architecture**: entry table + capability predicates + persisted collapsing
   (`close-gui/web/sidebar-ia.js`, `close-gui/web/index.html:169`). The digit shortcuts added then
   were all deleted in 1.5.0; today the sidebar binds only Esc.
2. **Close item layer**: item / task / brief, dispatched to an independent session, status written back, one review on completion
   (`close-gui/src/items.rs:205/315/420`, `close-gui/src/runtime.rs`).
3. **Task list isolated per conversation**: the panel is keyed by session id, and finishing only affects its own conversation
   (`close-gui/web/todo-panel.js`, `close-gui/web/app.js:11254/11357`).

## Backlog (status after the 2026-12-17 4.0.2 review)

- **Filled in** -- model-driven context compaction (section 6): 4.0.0's `ProviderSummarizer` /
  `ResilientSummarizer`, `Agent::summarize` chained summarization and `context_checkpoint`
  model folding; the deterministic summary is only a fallback.
- **Deferred (partially filled in)** -- the unified "one error -> one next step" entry for failure paths (section 8):
  provider failures already unify three kinds of next steps + a retry banner; a unified recovery component across all panels is a UX redesign,
  not a source-package todo, and is left for a later UI version.
- **Filled in** -- the three-step first-run wizard (section 1): v3.1.1's `wizard.js` three steps (model -> connection test -> workspace/security),
  test `close-gui/tests/v313_g04_setup_wizard.rs`.
- **Filled in** -- command palette (`command-palette.js`, Ctrl+K, including the shortcut sheet) and the local plugin/MCP management panel
  (`extensions-panel.js`); **deferred** -- sidebar drag-to-resize (currently a fixed `--sidebar-w`; it is a visual enhancement and
  needs separate interaction regression).
- **Deferred (by version agreement)** -- automatic breakdown of items, automatic reordering, cross-day tracking, multi-model scheduling (Phase 2):
  Close mode stays Beta in this version with focus on polishing the experience; removing Beta and the Phase 2 capabilities is left to the next version.

## What cannot be claimed

- The App Server snapshot has no version tag; the line numbers hold only for that tree;
- This is a UX gap list and contains no performance or cost benchmarks;
- The "alignment" in section 3 means information architecture, not a pixel-level replica;
- Review of items requires the user to configure an advisor model themselves; when none is configured the brief states "not reviewed".
