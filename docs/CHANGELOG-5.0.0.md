# Close Agent 5.0.0

5.0.0 is the Close mode graduation release. Close leaves Beta, the CLI can open and run the whole Close orchestration without any GUI process, and Close gains its own local Super Agent paradigm — **Atelier** (P0 slice, `close super`). The GUI recovers the thinking-stream fade and gains live folded activity summaries with persistent expand; undefined/unmapped events let the model narrate what it is doing in a quiet side note. The CLI interface is English only, the GUI keeps all its languages, and auto-update is open to every platform with Linux and Windows CLI executables.

## 1. CLI and GUI are independent

### Root cause
- `close close <goal>` and `close item dispatch` talked to the desktop app through `runtime.json` and its HTTP API; with no GUI running they failed with "the app is not running".
- The shared Close tools (`close_plan`, `close_dispatch`, `close_status`, `close_stop`) sent commands into the GUI runtime's command channel. Headless states (`ServerState::headless`) had no consumer for that channel, so dispatching always failed in the TUI, `close ask` and every headless front end.

### Changes
- `close-gui/src/close_ops.rs` gained a pluggable local dispatcher (`LocalCloseRuntime`: dispatch, cancel, summary turn). The GUI path still uses the GUI command channel first; only when no consumer exists does it fall back to the installed local runtime. `close_stop` falls back to the local cancel.
- New `close-cli/src/close_local.rs` implements that runtime with `headless::run_turn`: one background thread per child session (`SessionTarget::Ensure`), per-session cancel flags, settlement through `items::settle_task`, task cards folded into the Close conversation, one summary turn when every task finishes, interrupted-task recovery on start, and cross-process stop-all detection by polling the task row (100 ms).
- `close-cli/src/headless.rs` injects the Close prompt for `kind = 'close'` conversations (except the summary turn), so a CLI-created Close conversation behaves like the GUI's.
- `close close <goal> [--new] [--wait] [--status] [--json]` uses the HTTP path when an app answers and otherwise runs locally against the shared `close.db`; `--status`/`--json` read the item directly. `close item dispatch` gains `--wait` and falls back to the local runtime when there is no live GUI (stale `runtime.json` included). `close item stop-all` and `close item cancel` work locally; a stopped task is persisted as `stopped` and a running process cancels it at its next checkpoint.
- Tests: `close-cli/tests/v500_cli_close.rs` drives the real binary with no GUI process, no `runtime.json`: `close close --new ... --wait` runs `close_plan` → `close_dispatch`, executes the child task, settles it, appends the brief and replies; a second process reads the item back; `close item stop-all` stops a long-running task from another process (the running process observes the row and exits cancelled); `close item dispatch --wait` succeeds even with a stale `runtime.json`.

## 2. Close leaves Beta; Atelier local Super Agent paradigm (P0)

### Beta removed
The Beta badge is gone from the GUI (`index.html`, sidebar, rail, title chip, `close.beta` key in every dictionary, `app-tools.js`, `sidebar-ia.js`), from the CLI help text, from the Close tool prompt and from the public documentation. `close-gui/tests/v402_close_mode.rs` and `close-gui/tests/v140_items_sidebar.rs` were updated because they pinned the old product decision (Beta badge required); the test cases remain and assert the new contract (no Beta marker).

### Atelier — original local paradigm
Atelier (Contract Atelier) turns Close from a conversational orchestrator into a deterministic workshop. Design axioms, loop and recovery rules are documented in `docs/ATELIER.md`. P0 ships:

- `close-core/src/atelier.rs` — no model, no network, no platform-specific dependency:
  - contracts with deliverable, prompt, executable acceptance (`checks` with exit code / stdout substring / timeout, required `artifacts`, `write_scope`, `forbid`, optional `rubric`, `before = n/a|pass|fail`, `deps`, `attempt_limit`);
  - validation: unique ids, non-empty fields, executable acceptance or rubric, dependency DAG acyclicity, attempt limits;
  - baseline probe: a `before = fail` contract whose checks already pass on the untouched workspace is refused as `vacuous_acceptance` before anything is written;
  - mission ledger: append-only JSONL at `<data>/atelier/missions/<id>/events.jsonl`, SHA-256 hash chain (`seq`, `prev`, `at`, `event`, `hash`), fsync per append, deterministic projection from events, torn-tail recovery (a corrupt last line is truncated; corruption earlier is an error);
  - Forge: leases with attempt numbers; restart recovery reclaims leases that belonged to a dead process;
  - Prove: fixed-order deterministic gate (forbidden paths → write scope → artifacts → checks) producing structured witnesses with a stable signature; workspace snapshots compare content hashes and report changed files;
  - Witness-driven repair: a repair contract `<id>.rN` carries the counterexample and is bounded by the repair budget; repeated witness signatures or an exhausted budget block the contract and the mission with a concrete reason;
  - Land: receipts (changed files, check results, artifact hashes, attempts) and `MissionLanded` only when every root is landed or resolved by a landed repair;
  - Distill: propose-only memory file beside the ledger (`memory-proposals.json`), never a global write;
  - 9 unit tests cover validation, hash chain + torn tail, vacuous acceptance refusal, gate order, repair landing, blocked missions, dependency ordering and plan parsing.
- `close-cli/src/super_agent.rs` — `close super <goal> [--json] [--no-verify] [--rework N] [--resume]`:
  - Frame: a Planner session returns contract cards as structured JSON; the kernel validates them; a refused plan gets one revision round with the kernel's exact reason. A Close item is created and mirrored.
  - Forge: each ready contract runs in its own child session (persisted in `close.db`); the prompt carries deliverable, acceptance checks, scope and instructions;
  - Prove: deterministic gate result plus an independent Inspector session (fresh context, never sees the Artisan's reasoning) returning `pass`/`fail` with reason and evidence; `--no-verify` skips the Inspector;
  - Land/Distill: the item brief records commission, witnesses, lands, final report and blocked reasons; item status becomes `done` after landing; a proposal file is written;
  - Recovery: re-running the same goal resumes the newest active mission from the ledger, never re-plans, never re-runs landed contracts, reclaims leases left by the dead process and continues to a terminal state.
- Tests: `close-cli/tests/v500_super.rs` (4 end-to-end tests against a scripted loopback provider, real binary, isolated data root, no GUI): full loop with a vacuous first plan refused → revised plan → dependency ordering → Inspector failure → repair contract → pass → land → memory proposal → Close item persisted and readable from a second process; `--no-verify` path; repair-budget exhaustion blocks the mission with a reason; crash resume after a leased-but-unfinished contract calls no Planner and lands the mission.

### Deliberately not in 5.0.0 (roadmap in `docs/ATELIER.md`)
P0 is the deterministic core and one complete local CLI loop. Not implemented yet: parallel concurrent leases with write-set locks and per-contract worktrees (P2); richer diff/line/schema probes and transactional land with rollback (P3); Archivist proposals with provenance/superseding, risk tiers L0–L4 and a separate inspector provider profile for model independence (P4); GUI mission cards and a legacy-tool bridge into the kernel (P5). The ledger schema is versioned (`ATELIER_SCHEMA = 1`).

## 3. Folded live summaries and persistent expand

- New frontend slice `close-gui/web/activity.js` (registered in `index.html`, `close-gui/src/server.rs` embedded assets and `app_js_source`, and the split-size test). It upgrades the existing turn header into an activity block whose body is the existing trace DOM (thinking block, tool groups, tool cards) — no parallel render tree, no cards deleted.
- The collapsed header is generated from real agent events and DOM: edited files (deduplicated), read files, thinking segments, commands, searches, sub-tasks, other/external tool calls, failures, modules touched, and a live “what is happening now” part (`Reading utils.js`, `Running cargo test`, `Waiting for your approval: ...`, `Retrying the model request (#N)`, ...). Order is fixed; at most four completed parts plus `+N more`; truncated arguments mark the counts as partial (`(partial args)`).
- Auto-fold rules (same constants in GUI and CLI): failed/blocked/cancelled/error terminal states, stuck/hanging/retry anomalies, ≥ 2 failures, ≥ 8 tool calls, ≥ 10 thinking segments, ≥ 6 edited files or ≥ 90 s run time. Rules fire once per block (`latched`); a user decision always wins and is never overridden by a later rule or event.
- Persistent expand: user-expanded blocks are stored in `localStorage` under `close.trace-fold.v1` (`{version: 1, open: {"<block-key>": {"at": ms}}}`), LRU-capped at 500 entries. Keys are stable across reloads (`seq:<seq>` or `ts:<ms>` for replayed turns, `live:<task_id>` for a live turn, reconciled to the stored key after history refresh). Only explicit user expansion is stored; replay applies stored expansion after the default fold.
- CLI parity: the TUI folds tool runs into one activity block per turn with the same summary templates and auto-fold rules, shows a leading cursor on the selected block, moves between blocks with `[` / `]`, toggles the selected block with `e`, keeps `Space`/`Enter` as the global receipt toggle, and renders the expanded block with file, thinking, module and tool rows. Fold overrides are keyed `<session_id>:<turn_start_seq>`, persist across redraws and session switches and are written to `<data>/tui-folds.json`.
- Templates `act.*` (48 keys) were added to `close-core/data/tool-text.json` with identical key sets in the Chinese and English columns and regenerated into `close-gui/web/tool_text.js`; the tool-text byte-equality test passes. New GUI chrome keys `activity.*` were added to both base dictionaries; the seven overlay locales fall back to English. Tool rows now fall back to English for non-Chinese languages instead of Chinese.
- Tests: `close-gui/web/tests/fold_summary.test.js` (real harness: counting, live summary, default fold, expand stored, reload restores expansion, abnormal turns fold) and `close-cli/tests/v500_tui_fold.rs` plus TUI unit tests cover the CLI side.

## 4. Undefined/mapped events narrated by the model

- New control line `[SAY] <one sentence>` (same family as `[REFLECT]` and `[STEP_DONE:n]`), parsed and sanitized by `close-core/src/narration.rs`: only a line start counts, partial prefixes are held across streamed chunks, an unclosed final line is extracted at stream end, the line never enters the visible answer or a tool result, markdown is stripped, one line is capped at 160 characters and credential shapes (tokens, bearer values, URL credentials, 32+ hex runs) drop the whole note.
- The framework only *invites*; the model decides. An unknown tool name (not one of the 84 built-in names: MCP, plugin or self-evolved tools) gets one English invitation appended to the model-visible tool result at the single agent-loop injection point; an unmapped protocol/loop event type gets one English invitation as a non-tool context line before the next model request. Invitations are deduplicated per session per name/type, capped at 2 per turn and 10 per session, and skipped for sub-agents, denied/pending approvals and credential-looking output.
- Anti-spam: at most 3 notes per turn, near-duplicate text skipped (bigram Jaccard ≥ 0.8), counters exposed for tests.
- Transport: `AgentEvent::Narration { task_id, call_id, text }` serializes as `{"type":"narration","task_id":...,"call_id":...,"text":...}`; the same message exists in the app-server protocol (`ServerMessage::Narration`, now listed in `TAGS`, documented in `docs/v3/PROTOCOL.md` and covered by `protocol_v12`) and in the CLI app client (`CliEvent::Narration`). The runtime persists each note as a `role = system` row `[narration] {json}` and excludes those rows from rebuilt model context and compaction summaries.
- Rendering: the GUI draws a quiet `.narration-note` beside the matching tool card or assistant bubble (label via i18n, deduplicated by call id/text, replayed from history); the TUI draws `Note: ...` beside the dialogue. Narration never counts in activity summaries and never appears as a tool row. Unmapped GUI frames are logged once per type instead of being silently dropped.
- Prompts: one short English bullet per wire contract explains `[SAY]` and when to stay silent; the prompt snapshot hashes in `close-core/tests/v110_prompt_pack.rs` were re-recorded (old − new values and the named change are written in that test), with no size assertion relaxed.
- Tests: `close-core/tests/v500_narration.rs` (13), `close-app-server/tests/v500_narration.rs` (2), `close-gui/tests/v500_narration.rs` (3), core unit tests (10), `close-gui/web/tests/narration.test.js` (4).

## 5. Thinking-stream gradient restored

- Root cause: since v4.3.0 the reflection branch for real `.ref-think` hosts replaced the whole block with `innerHTML` on every tick and returned early, so the `streamTyperBatch` path that wrapped each new batch in `<span class="stream-fade ref-fade">` (150 ms opacity 0 → 0.7) never ran. The CSS keyframes were still present; the JS path bypassed them. The older Boa test used a bare `div` without `.ref-think`, so it never exercised the real path.
- Fix: streaming reflection updates go through a staged markdown render that keeps unchanged blocks and applies `stream-fade ref-fade` only to newly arrived/changed tail blocks; the final flush and click-to-expand render once without animation; reduced-motion still yields plain text nodes; the gradient keyframes and reduced-motion rules remain in `style.css`.
- Tests: `close-gui/web/tests/think_markdown.test.js` gained cases against a real `.ref-think` host (fade class on streamed tail, reduced-motion without fade, no animation on flush, CSS keyframes present); all web tests pass.

## 6. English-only CLI, multilingual GUI

- The CLI/TUI is English only (v5.0.0): `close-cli/src/i18n.rs` resolves every terminal lookup to English (the locale tables are no longer reachable from UI paths), the TUI default language and all defaults are English, and tool rows read the English column. Existing tests that asserted Chinese frames were converted to assert English (same assertion strength, listed in the delivery report).
- The GUI i18n catalogues under `close-gui/web/i18n-*.js` are untouched apart from removing `close.beta` and adding `activity.*` in English and Chinese; switching languages in the GUI still works for all nine locales (overlay locales fall back to English for new keys, as documented in Settings).

## 7. All-platform auto-update and cross-platform executables

- `close-core/src/update`: new `executable` package kind (single self-contained CLI executable). `manifest.rs KINDS` accepts `app-bundle-zip`, `portable-zip`, `appimage`, `executable`; manifest validation no longer implies any platform whitelist.
- Platform resolution (`resolve_platform_key`): exact platform key → running OS family (`macos`, `windows`, `linux`, covering unknown architectures of a known OS) → generic keys (`generic`, `portable`, `any`, `all`). An unknown OS never borrows another OS's family entry. `Available::asset_for_current` uses the same chain, and `close update check` marks the serving entry.
- Install handling: an executable stages as one file, is its own install root (`close`, `close.exe`, `close-mcp`, `close-mcp.exe`), and the helper swaps the file, keeps it executable and exits without a boot-marker wait. Existing app-bundle and portable-zip helpers are unchanged.
- Release configuration (`docs/release-format.toml`, `docs/RELEASE-FORMAT.md`, `scripts/release-manifest.py`, `scripts/check-release-config.py`) registers the actual 5.0.0 producers: macOS app-bundle ZIP (`scripts/build-macos-dmg.sh -> scripts/package-macos-app-zip.sh`), Linux executable and Windows executable (`scripts/build-cross-cli.sh <linux-x86_64|windows-x86_64>`). OS-family and generic archive names are supported for uncommon platforms.
- New `scripts/build-cross-cli.sh`: cross-compiles the `close` binary with cargo-zigbuild and zig cc (no system cross toolchain, no libssl-dev). Neutrality fixes needed to get there: workspace `reqwest` no longer enables the native-tls default (rustls-tls was already on; removes OpenSSL from Linux builds), Linux builds build `libdbus-sys` vendored from source (no `libdbus-1-dev`), and three missing `unsafe` blocks around `GetLastError` in `close-core/src/sandbox_windows.rs` were fixed so the Windows target compiles.
- Tests: `close-core/tests/v500_update_all_platforms.rs` (6 tests: executable kind, arbitrary/generic manifest keys, exact → family → generic resolution, `asset_for_current`, executable helper scripts, CLI install root/staging); `scripts/tests/test_release_config.py` gained a test that `latest.json` carries macOS app-bundle ZIP, Linux and Windows executables and a generic archive while manual installers stay out.

## 8. Version bump and archive hygiene

- Every version surface is at 5.0.0: workspace and crate manifests, `Cargo.lock`, `CORE_VERSION`, `close-app/tauri.conf.json`, `build/runtime-manifest.toml`, `build/runtime-lock/*.json`, `COMMIT.txt`, SDKs, the example plugin, `tools/sfx`, architecture/README docs, `AGENT_ATLAS.md`, and this changelog.
- Public documentation is English and vendor-name free; new `docs/ATELIER.md` and this file are registered in the source-archive keep list. All source files remain below 10,000 lines; no test was deleted, ignored or weakened.

## 9. Verification (recorded at packaging time)

- Isolated full workspace test (`CLOSE_CODE_HOME` / `CLOSE_CODE_DATA_DIR` pointing at empty ASCII directories, `CLOSE_CODE_KEYRING=memory`, isolated `CARGO_TARGET_DIR`, `cargo test --workspace --no-fail-fast -- --test-threads=1`): **376 test binaries, 5922 passed, 0 failed, 6 ignored** (the six pre-existing ignored tests; none added in 5.0.0). Clean run on commit `d923a47`.
- Frontend: `node --test close-gui/web/tests/*.test.js` — **52 passed, 0 failed**.
- Static gates, all 0 mismatches: platform-audit (197 platform-API hits, 0 unguarded), local-only-audit (107 surfaces, 0 violations), workflow-audit (10 files / 15 jobs, 0 problems), brand-check (129 allowlisted mentions, 0 outside), i18n-docs-check (39 pairs, 0 problems; that gate was retired in v5.3.1 and replaced by `scripts/english-only-check.py`), doc-claims (0 mismatches), map-check (24 top dirs, 13 crates, 84 tools, 215 path refs, 0 missing), pin gate (3 pinned, 0 unpinned, 0 problems), check-release-config (OK, 4 update-asset rows), script unittest suite (96 tests OK).
- Source archive: `scripts/package-source.sh` then `scripts/verify-source-package.py` — **verify PASS**, English-only and vendor-name-free public documentation; the result is recorded in the delivery `source-verify.json`.
- Packaged-artifact QA (evidence in the delivery `qa-screenshots/` and `logs/`): real Chrome over CDP against the packaged app server (folded and expanded activity summary, thinking-stream fade, persistent expand after reload, narration notes, Close panel and entry without Beta, English/Chinese UI switch); real PTY session of the packaged `close` binary (English-only TUI even under a Chinese locale environment, live fold header, `[`/`]` + `e` expand, `Note:` narration); packaged CLI with no GUI process (`close close --new … --wait`, `close item show`, `close super … --json`); Linux ELF x86-64 and Windows PE32+ x86-64 executables checked for format and embedded 5.0.0 strings.
- Installed app: `/Applications/Close Agent.app` 5.0.0 — build-info, code signature and bundle hash checked against the packaged app; `~/.close-code/config.toml` sha256 unchanged by the install.

## 10. Known gaps in 5.0.0

- Atelier is a P0 slice (see section 2 and `docs/ATELIER.md`): parallel leases, per-contract worktrees, transactional land rollback, Archivist promotion and GUI mission cards are future stages.
- The standalone Linux/Windows executables are CLI-only builds; the desktop GUI on those platforms continues to use the existing packaging paths.
- The Inspector runs in a fresh context but uses the same configured provider profile; provider/model independence is a P4 item and is reported honestly (`independent` means context-independent).
- Provider/model independence, GUI cross-compilation for Linux/Windows and real-machine GUI QA on those platforms are not part of this release.
