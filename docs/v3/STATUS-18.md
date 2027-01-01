# v3.0 eighteen defects: what the situation is now

> **Historical snapshot, not the current statement.** This page is the v3.0 baseline record from 2026-12-11, kept for the archive only.
> The 4.0.0 release of 2026-12-15 has implemented: default kernel sandbox on all three platforms, scheduled tasks/goals/teams/workflows, long-term memory, image generation, `present`/document tools, the `ask` full-automation flag, the `serve` daemon, 9 Settings tabs, 33 TUI commands, etc.; for the current statement see `README.md`, `docs/USER_MANUAL.md`, `docs/CAPABILITY-MATRIX.md` and `docs/CHANGELOG-4.0.0.md`.

Recorded: 2026-12-11. Baseline `99bc47d` (2.2.1); this round's commits are in `git log --oneline`.
Measured environment: isolated instance (`CLOSE_CODE_DATA_DIR=/tmp/close-qa-data`, a separate `CLOSE_CODE_HOME`),
local model `qwen4-35b-a3b` (127.0.0.1:8084), built-in browser operating port 8799.

Legend: **verified** = there is on-site evidence from a successful run; **fixed, not verified** = code and tests both exist, but it was not observed running in the real interface;
**not done** = no change this round.

> **2026-12-13 review (v3.0.6 documentation alignment)**: the three items in the table below that were judged not to hold have been corrected in place and dated --
> #16 "CLI lags the GUI" (`close-cli/src/parity.rs` + the 30 `parity::` dispatches in `main.rs`),
> "no real sandbox on Linux/Windows" in the gap list on line 75 (the default build has **no kernel sandbox on any platform**:
> `close-core/Cargo.toml` `default = []`, the macOS backend sits behind `platform-native`, see
> `close-core/src/sandbox.rs:103-105` and `134-144`), and the wording in "not yet done" that still treated #16 as pending.
> The other rows in the table are records measured on the spot on 2026-12-11, kept as they were and not rewritten retroactively.

| # | Defect | What the situation is now | Status |
|---|---|---|---|
| 1 | Sidebar "..." opens a blank panel | The three menu rows (Rename / Pin / Delete) are the 1.6.1 fix; this round did not touch that code, nor re-test the click | Not re-tested |
| 2 | Double-clicking the title turns into rename | Single click = switch, double click = rename is the 1.6.2 choice; this round did not touch that row-click detection in `app.js` | Not re-tested |
| 3 | "New task -> Close" does not create | `POST /api/close/session?new=1` creates a new session every time. Measured this round: the new one got `2cf07009...`, different from the existing session; old databases still open directly (no migration required) | Verified (backend path) |
| 4 | The brief paragraph collapses by itself after a few seconds | 1.7.0's "do not redraw when the signature is unchanged + expanded state survives redraws" is still in `close-rail.js`; this round did not re-run that interaction | Not re-tested |
| 5 | Close sessions are always called "Close" | Root cause: when creating a session the title is hard-coded to `"Close"`, while the naming flow only treats `"New chat"/"new"/""` as unnamed and returns on the first line. After switching to deciding the sentinel by session type, the measured title of the same session went from `Close` to **task dispatch** | **Verified** |
| 6 | Close does not split or dispatch | After fixing `worker_down`, measured: give one goal -> plan 1 task -> dispatch to an independent session -> done -> report (the brief of `/api/close/state` has the full chain, the task card shows "completed 1/1") | Verified (single-task scale) |
| 7 | Tool rows are too empty | Root cause: the row-leading summary only recognized `code/path/query`, while the main parameter of `run_shell` is `command`, so only the label or raw JSON remained. Now the row starts directly with `$ cargo test --workspace --no-fail-fast`; edits show the file path, searches show the pattern, multi-line commands fold into one line; elapsed time is still at the end of the row | **Verified** |
| 8 | Too many tools, too similar | `MODEL_EXPOSED_TOOLS` now has **22** entries (the list says 18) and the implementation still has **43** -- the exposed surface shrank, the implementations were not merged | Partial |
| 9 | Markdown table column widths collapse | 2.0's `width: max-content` + cell `min-width` are still there; this round only added width rules for chart blocks and did not touch tables | Not re-tested |
| 10 | The interface moves half a beat late | The root cause is not the tool stream (measured: tool events and card insertion happen in the same millisecond), but the 2-3 second polling of the right sidebar. The `/api/events` protocol stream previously had three independent errors (path, method, handshake name) that made it never connect; after fixing them, the right rail became event-driven (250ms coalesced refresh), keeping a 2s tick as fallback | Fixed, not verified |
| 11 | The right side only has a task list | The workbench gains a "subagents" tab: one row per subagent (status dot / task / steps / call count / ticking elapsed time); click to show live logs in place. The panel goes through the event stream (`window.AppServer.subscribe`), falling back to 2s polling only when the stream degrades, and only while the tab is visible. Also fixed "the body text is squeezed into vertical columns when the workbench and the Close sidebar are both open" (the body is 483px now, the rail automatically yields) | **Verified** (empty state, switching, layout; no running subagent to watch live logs) |
| 12 | The top bar only has the title and model | Existing: three chips -- subagent count, background task count, update notice. This round adds two entry points, "Terminal" and "Deliverables", which open straight into the corresponding tab | **Verified** (the terminal entry switches to the terminal tab) |
| 13 | The settings page is thin | It actually has 6 panels: Model / Usage / General / Security / Advisor / Tools; switches write config and hot-reload. It was **not** reorganized into the five groups "Preferences / Plugins / Management / Coding / Archive" | Partial |
| 14 | Can't insert images in answers | Added `chart-block.js`: a `` ```chart `` fence + small JSON -> bar/line/pie SVG, inserted inline in the sentence. Parse failure degrades to source plus a one-line hint. Measured 4 bars/4 axis labels, with text before and after all present | **Verified** |
| 15 | Approval is a modal overlay | `tool_card.js` was already an inline card (Allow once / Deny, turns gray in place then confirms), not a modal. This round did not trigger a real approval | Exists, not verified |
| 16 | CLI lags the GUI | ~~The CLI was not touched this round~~ **(2026-12-13 review: this conclusion has been disproven by the code)** `close-cli/src/parity.rs` (1022 lines) moves the GUI's read/write surface into the terminal, `main.rs` has 30 `parity::` dispatches covering `session list/fork/revert/archive/search/new/show/rename/pin/delete/truncate`, `settings show/set`, `plan`, `jobs`, `undo`, `changes`, `files ls/cat`, `allowlist`, all reading and writing the GUI's own `close.db` and config, with no separate storage | **Fixed (not in this round)** |
| 17 | Update notifications never arrive | The mechanism is complete and genuinely GitHub-driven: `update.rs:159` requests `https://api.github.com/repos/{owner/name}/releases/latest`, after which signature verification, download, install, rollback on failure and the top-bar chip are all there. What is missing is the external condition "a published Release + configured repo", so end-to-end measurement was not possible this round | Mechanism present, not verified |
| 18 | No image generation | Not implemented. Every `image` in `openai_provider.rs` is **visual input** (sending an image to the model as `image_url`); there is no `/images/generations`-style generation call and no corresponding tool | **Not done** |

## Fixed in passing (not on the list, but blocking the items above)

- **`worker_down` after switching models**: `POST /api/model` made the worker thread panic -- constructing `reqwest::blocking::Client` in an async context and dropping its internal tokio runtime is exactly the usage tokio explicitly panics on. Switch the model once and every request afterwards returns `worker_down` until restart. Changed to rebuild the provider in the blocking pool.
- **Two right-side panels squeezing each other**: when the workbench and the Close rail are both open, only about 100px of body remains and Chinese text becomes a vertical column of one character per line. While the workbench is open the rail yields, and `#stage` has a minimum width.
- **The source package was not neutral**: the packaging script copied CHANGELOG and review prompts into the zip, and historically missed 14 `CHANGELOG-*` files, 4 `HANDOFF-*` files, `AI_HANDOFF.md` and the comparison page. Changed to force-exclude them and assert their absence.

## Engineering level (E1-E7)

| Item | Current state |
|---|---|
| E1 Every module has a call site | `reload_providers_into`, fixed this round, is a real call site; the rest was not audited systematically |
| E2 Every commit builds on its own | Both commits this round ran `cargo check`/`build` before committing |
| E3 No platform API without a cfg guard | `platform-audit.py`: 93 hits / **0 unguarded** |
| E4 Frontend single file <= 4000 lines | **Not achieved**: `app.js` is about 14,900 lines. All new features this round landed in new files (`chart-block.js`, `workbench.js`) and did not lengthen it further |
| E5 One thing has only one path | Not addressed systematically |
| E6 On test failure, fix the implementation first | Followed this round: a bare `border-radius:10px` changed to radius tokens; missing i18n keys filled in; the prompt hash re-recorded for the new content with the single reason stated in the test |
| E7 Once wired, it must actually run | The `/api/events` client previously pointed at a non-existent route, which is "wired but idle"; connected this round |

## Four green lines (end state of this round)

- `cargo test --workspace --no-fail-fast`: **all 131 test targets ok, 0 failed** (the only earlier failure was a missing i18n key for a new tab; after filling it in, the rerun passed).
- `cargo check --workspace` / `cargo check -p close-core --features platform-native`: 0 error.
- `python3 scripts/platform-audit.py`: 0 unguarded.
- `python3 scripts/verify-source-package.py /tmp/pkg/Close-Agent-Source-2.2.1.zip`: **PASS** (620 entries).

## Not yet done (sorted by value)

1. Frontend split (E4): `app.js` 14.9k -> within 4k. This is the cost source of every later UI change.
2. Five-group settings reorganization (#13). (#16 CLI alignment has already been done by `close-cli/src/parity.rs` -- 2026-12-13 review)
3. Image generation (#18): needs a provider `/images/generations` path and one new tool.
4. Stream-break experiment (behavior acceptance of #10): kill `/api/events` and confirm degradation and automatic switch-back.
5. Publish a GitHub Release and measure the update notice for real (#17).
6. Comparison wording in source comments: competitor names appear in 48 files (mostly comments). The file-name level is cleaned up; the content level is not.

## Corrections (2026-12-11 second measurement)

In "not yet done" above and the gaps of section eight, three items did not match the code and have been corrected per measurement. This correction is kept so that future maintainers do not re-check items that are already fixed.

| Earlier claim | Reality |
|---|---|
| No jobs index (gap B) | Exists: `close-gui/src/jobs.rs:1993 api_jobs`, `GET /api/jobs` (`server.rs:289`), `register_job_tools`, `reconcile_orphans` |
| Permission rules cannot be written at runtime (gap D) | Exists: `PUT /api/permission_rules` (`server.rs:282`), and at startup `seed_permission_env_from_file` (`server.rs:168`) loads the rule file into environment variables. What is unverified is the end-to-end path from an interface button to the file |
| The kernel has 0 event emit points, the frontend can only poll (last row of the table in section eight) | The kernel indeed emits none, but the GUI layer emits its own: `state.broadcast(AgentEvent::...)` appears in several places in `close-gui/src/runtime.rs`; the push chain is real |

Gaps that still hold: deliverables index (C), dual-track kernel and GUI events (should be merged into one), 21 model-visible tools rather than the 18 the list says, **kernel-level sandbox (all platforms, not just Linux/Windows; the default build only has the in-process allowlist, see `docs/v3/INSTALL.md` for the statement)**, no image generation, no scheduled tasks.

The criterion definitions and the table against the seven main lines are in `~/Desktop/develop/Close-Agent-3.0-capability-table.md` (not in the repository, to keep competitor names out of the source package).

## Frontend modularization: three rounds without success, decided not to do it

Recorded: 2026-12-11 (end of R5). The three rounds were R2-B, R3-A, R4-E; none of the three landed.

### What it looks like now

- The five `close-gui/web/app-*.js` files total about 14,900 lines, with an **`import`/`export` count of 0**;
- `index.html` still loads 19 plain `<script>` tags in order, and the five files share a single global lexical scope;
- There is no `legacy.js` and no `scripts/module-graph.py`;
- The files are five slices cut at top-level seams by line count, not modules with boundaries: change a function name in slice A and slice B blows up only at runtime.

### Why it was not done (recorded honestly, not an excuse)

1. **Scale**: the five slices have 882 top-level declarations and 85 top-level side-effect statements (`app-shell.js` alone has 67 of them, which is the boot wiring).
   Turning it into an acyclic ESM requires first hoisting those side effects into an explicit `init()`, then building the import graph; that is a rewrite, not a rename.
2. **Verification cost**: the criterion requires "delete any one file and only the files that truly import it report errors; interface behavior stays identical item by item".
   Every attempt needs item-by-item regression in a real browser (tool rows, charts, degradation, settings write-to-disk, stream-break recovery), and each round's time went elsewhere.
3. **Asymmetric risk**: a half-finished ESM makes the page go blank outright (TDZ during module evaluation), far worse than "five classic scripts".
   In all three rounds I chose not to leave a half-finished product.

### Decision

**No fourth round will be scheduled.** The frontend stays as it is: five files, classic scripts, shared global.
If it is done in the future, the starting point is not editing file headers but first collecting the 67 wiring statements in `app-shell.js` into one `boot()` and verifying once;
then adding explicit exports slice by slice; and only then switching to `type="module"`.

### Risks that remain (not the kind module-graph.py can replace)

- **No scope boundary**: the five slices share one global; a duplicate name overwrites, and it only shows up at runtime. Snapshot tests can pin pure functions like `toolLine`, but cannot pin "who changed the global `state`".
- **Order is dependency**: the `<script>` order in `index.html` is an implicit contract; swapping it produces no compile error, only `undefined` in some branch.
- **No tree-shaking or lazy loading**: the whole frontend is evaluated at once, and a top-level throw in any slice leaves the page stuck on the startup screen (`boot-guard.js` is only a fallback notice).
- **Parallel changes step on each other**: two people editing code with different responsibilities can still conflict in the same file.
- **Lines per file**: `app-shell.js` 2,290 lines, `app-chat.js` 3,931 lines; still within the 4,000-line budget, but there is no mechanism to keep shrinking it.

### Alternative constraints already in place

- Each slice has a clear responsibility comment;
- New capabilities land in independent files first (`chart-block.js`, `workbench.js`, `image-settings.js`), keeping growth of the five main files in check;
- Pure logic (`toolLine`, `railSignature`, `formatGroupDuration`) has executable snapshot tests that pin behavior.
