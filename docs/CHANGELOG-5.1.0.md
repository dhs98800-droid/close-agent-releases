# Close Agent 5.1.0

Release date: 2026-12-28. This release fixes two TUI transcript defects found in
5.0.0 and completes the Atelier local Super Agent roadmap from P0 through P5,
including a GUI mission view and a terminal mission inspector. No cloud account
or cloud service is required or added; all state stays local.

## 1. TUI: Ctrl+C commits the interrupted turn exactly once

Root cause: on cancellation the worker sends the turn's cumulative answer, and
the old handler re-pushed that text whenever the live stream buffer was empty.
After a tool call the step paragraph had already been committed, so it appeared
twice; interrupting before any output on a later turn even re-appended the
previous turn's assistant answer. The persisted row also diverged from the
committed message: the live transcript dropped the stop marker that history
kept.

Fix:

- Track the message base of the current turn and only commit text that has not
  been committed yet: the live stream buffer when present, the cumulative
  answer only for a non-streaming provider with no assistant row in this turn,
  otherwise a single stop marker row. Earlier turns are never touched.
- `Done` persists exactly the paragraph committed by that event. Intermediate
  paragraphs are persisted at tool boundaries by the worker, in true order
  (assistant paragraph row, then tool row), matching the GUI runtime's history
  shape.
- `Cancelled` commits one row: the fresh partial text plus
  `[interrupted before the turn finished]`, or the stop marker alone when an
  earlier paragraph is already on screen. Live transcript and history replay
  show the same rows in the same order.
- Regression tests: `close-cli/tests/v510_tui_order_cancel.rs` covers cancel
  after a tool call, cancel before any output on a second turn, cancel during
  streaming, and reopening the session from the database. The packaged TUI was
  also driven through a real PTY with the packaged loopback provider
  (`QA_CANCEL_STEP`, `QA_CANCEL_STREAM`).

## 2. TUI: prose, thinking and tool blocks stay in true arrival order

Root cause: once a turn held two or more tool calls, the renderer drew the
whole turn's activity as one block at the first tool's timeline index and
skipped every later tool/reasoning item. Assistant text written between two
tool calls was therefore pushed below the entire tool list (the same class of
defect as the earlier thinking-block misplacement). Live streaming had a
second variant: a tool call only committed the streamed paragraph when the call
finished, so a running summary could appear above text already on screen.

Fix:

- Commit the in-flight streamed paragraph at `ToolCallStarted` (before the
  tool's live summary/row), so text keeps its real position above the call;
  `ToolCall` still commits defensively for callers without a start event.
- Render each turn's activity block as one segment per contiguous
  tool/reasoning run at that run's own timeline position. Each segment has its
  own summary (same `act.*` templates and fold state) and, when expanded,
  lists thinking and tools in arrival order grouped by consecutive class.
  A trailing live head is drawn at the tail for a running step that starts
  after text already shown; it never hoists the live indicator to an old
  segment. The answer live bubble stays at the tail.
- History replay reads the same rows the worker now persists at tool
  boundaries, so replay interleaves prose and tool rows exactly like the live
  transcript, collapsed and expanded.
- Tests: `v510_tui_order_cancel.rs` (multi-round text -> tool -> text -> tool
  -> text live + replayed, collapsed + expanded) and the updated
  `tui::render` order test. `v500_tui_fold.rs` was updated where it asserted
  the old whole-turn single summary (a per-segment summary now carries the
  thinking/tool classes of each contiguous run; assertion strength is
  unchanged and the new arrangement is stricter about order).

## 3. GUI mission view (Atelier P1/P5)

- New read-only API routes in `close-gui/src/server/atelier.rs`
  (`GET /api/atelier/missions`, `GET /api/atelier/mission?id=...`) with
  bounded strings, caps, 404 for unknown ids, and graceful errors for a corrupt
  ledger. No path traversal: only ids returned by `list_mission_ids` are
  accepted.
- New `close-gui/web/close-missions.js` panel plus a top-bar
  `Missions` button: mission list (goal, status pill, landed/total contracts,
  witnesses, tokens, events), mission detail (goal, workspace, created time,
  budget bars for tokens/checks/wall time, contract cards with status badge,
  dependencies, revision/parent, attempts, acceptance chips, witness badges,
  last attempt, inspector verdict, block reason and receipt with changed files
  and pass/fail check rows, witnesses section, memory proposals). Pure DOM
  with textContent only, refresh, back, Escape to close, language re-render.
- New i18n keys `atelier.*` in English and Chinese in `i18n-core.js`;
  overlay locales fall back to English.
- Tests: `close-gui/tests/v510_mission_view.rs` (HTTP-level through the real
  router with a real ledger) and `close-gui/web/tests/mission_view.test.js`.
- Verified in the packaged app with a real Chrome over CDP: mission list and
  detail render, budget bars, receipt check output, no Beta marker, Escape
  closes.

## 4. Atelier P0 to P5

### P1 — Contracts and views

- `close mission list|show|read|events|pause|resume|stop|promotions`
  (`--json` where useful) works from the ledger alone, with no GUI process.
  `close mission read <id> --limit N` is bounded: default 4000 characters,
  hard cap 20000, and truncation is explicit in the JSON (`truncated`,
  `total_chars`, `limit`, `max_limit`).
- `ContractSpec`/`Contract` gained an optional `context: Vec<String>`
  bundle (relative paths validated, no `..` escapes). The Artisan prompt
  includes bounded excerpts (at most 4000 characters total, explicit
  truncation marker) and the acceptance description lists the context.
- Legacy-item bridging: `close_plan` records a deterministic
  `m-legacy-<sha10>` Atelier mission (`LegacyBridged` event, status
  `legacy`, planned contracts, never auto-resumed) with the item id and task
  titles; it is idempotent and visible in `close mission list/show`. The hook
  is in `close_plan` only, not duplicated in `close_dispatch`.

### P2 — Kernel leases and parallel artisans

- New ledger events (all backward compatible, `ATELIER_SCHEMA` stays 1):
  `LeaseHeartbeat`, `LeaseReleased`, `LeaseExpired`, `MissionPaused`,
  `MissionResumed`, `MissionStopped`, `ContractRolledBack`,
  `ApprovalGranted`, `LegacyBridged`. Old 5.0.0 ledgers still project and
  verify byte-for-byte (new fields are `serde(default, skip_serializing_if)`).
- Write-set locks: `issue_lease_with` records owner and write set; two disjoint
  contracts may hold leases concurrently, an overlap returns `lease_conflict`.
  `heartbeat_lease`, `release_lease` and `expire_stale_leases` enforce TTL
  across processes; `recover_after_restart` remains for the single-driver case.
- `close super --max-parallel N` (default 1 = unchanged sequential path)
  runs independent ready contracts with disjoint write sets in concurrent
  Artisan turns; verification, Inspector, repair and landing are applied in
  deterministic order after the join, guarded by a process-wide mutex plus a
  per-mission `ledger.lock` file (atomic create, 30 s stale window).
- Pause/stop: `close super --pause` / `--stop` and
  `close mission pause|resume|stop` record the ledger state; paused/stopped
  missions issue no new leases. Stop releases live leases.
- Per-contract token slice: `--slice-tokens N` is frozen into
  `Budget.contract_max_tokens` at commission time; a contract that exceeds its
  slice is blocked with `contract_budget_exhausted`. Passing the flag on a
  resumed mission prints a note instead of mutating the frozen budget.

### P3 — Prove depth

- `max_diff_lines`: added/removed line counts from a LCS diff over the
  before/after snapshots; exceeding the limit produces a Witness.
- `requires_new_test`: requires at least one changed test path
  (`*test*`/`tests/`) in addition to the baseline negative probe.
- `artifact_schema`: artifact rules (glob path, minimum bytes,
  must/must-not contain) checked during `verify_contract_full`.
- Witness signature dedup across ancestors (`signature_in_ancestors`): a
  repeated counterexample anywhere in the repair chain blocks the contract as
  `repeated_witness`.
- Transactional land: changed files are backed up under the mission directory
  before landing; a post-land failure or `rollback_land` restores them,
  removes files that did not exist at land time and records
  `ContractRolledBack`, blocking the contract with `rolled_back: ...`.
- Evidence bundle: `write_evidence_bundle` writes
  `<mission>/evidence-bundle.json` (receipts, checks, artifacts, witnesses,
  file hashes); the driver rolls back if the bundle cannot be written.

### P4 — Distill, safety and offline

- `MemoryProposal` gained `provenance` and `supersedes`; verified missions
  also write `<mission>/promotion-queue.json` with pending entries only
  (`close mission promotions [--json]`). Global memory is never written.
- Risk tiers `L0`–`L4` (`RiskTier`, deterministic
  `classify_risk_parts` from write scope, forbidden paths, commands and
  deliverables) are stored on contracts and receipts and included in reports.
  `--approve-risk <tier>` / `--yes` gate higher tiers (default L4 keeps the
  5.0.0 behaviour); an unapproved contract blocks with a concrete reason.
- Role profiles: `--offline` forces local/offline provider profiles only and
  errors clearly when none is configured; `--provider <id>` selects the
  Planner/Artisan/Clerk profile and `--inspector-provider <id>` selects the
  Inspector profile. The Inspector verdict records the resolved model id and
  `independent = true` only when its profile differs from the Artisan's.
- `close super` prompts remain English-only, vendor-neutral and local.

### P5 — Parity, bridge and QA

- Legacy close tools bridge into the kernel as described in P1.
- CLI and GUI read the same ledger; the GUI mission view is section 3 above.
- `close-cli/tests/v510_atelier_e2e.rs` (9 end-to-end tests): real bug fix,
  fake-completion rejection, vacuous-acceptance rejection, crash recovery +
  stop, token slice exhaustion, risk tier approval gate, offline profile with
  an independent Inspector, replay/views/ledger consistency, and parallel
  disjoint contracts. `close-cli/tests/v500_super.rs` still passes (4/4) and
  `close-core` Atelier unit tests are 14/14 (9 existing + 5 new).

### Known limits after P5 (honest)

- Parallelism overlaps Artisan turns only; verification/Inspector/repair/land
  run deterministically on the driver thread after join. Two separate driver
  processes driving the same mission at once are not supported (the lock is
  best-effort with a stale window).
- `--stop` releases leases and records the stop in the ledger; it does not
  send an OS signal to a different live `close super` process.
- `--slice-tokens` is frozen at commission time; it cannot be changed on a
  resume.
- Legacy bridging is hooked in `close_plan` only, not `close_dispatch`.
- Rollback restores the post-attempt contents captured at land time and
  removes files that did not exist at land; it cannot reconstruct originals
  the Artisan itself deleted.
- The e2e "real bug fix" test uses the scripted mock endpoint to perform the
  file edit on the FORGE prompt (the scripted model cannot call tools); the
  kernel gates (baseline, diff, checks, artifacts, witness, land) are real.
- Atelier P1–P5 work is local and provider-neutral; no cloud integration,
  account login or provider-specific adaptation was added.

## 5. Version bump and tests

- Every version surface is at 5.1.0: workspace and crate manifests,
  `Cargo.lock`, `CORE_VERSION`, `close-app/tauri.conf.json`,
  `build/runtime-manifest.toml`, `build/runtime-lock/*.json`, `COMMIT.txt`,
  SDKs, the example plugin, `tools/sfx`, architecture/readme manuals,
  `AGENT_ATLAS.md`, and this changelog. Prompt snapshot hashes were
  re-recorded for the `CORE_VERSION` header change alone (no prompt text,
  tool description or assertion changed).
- No test was deleted, ignored or weakened. Two tests that asserted the old
  TUI layout (whole-turn single summary, fixed-order expanded sections) were
  updated to the new true-arrival-order contract and are listed in section 2.

## 6. Verification (recorded after QA and install)

- Isolated full workspace test on commit `520236e` (`CLOSE_CODE_HOME` / `CLOSE_CODE_DATA_DIR` at empty ASCII directories, `CLOSE_CODE_KEYRING=memory`, independent `CARGO_TARGET_DIR`, `cargo test --workspace --no-fail-fast -- --test-threads=1`): **379 test result blocks, 6114 passed, 0 failed, 6 ignored** (the six pre-existing ignored tests; none added). `logs/workspace-test.log`.
- Frontend `node --test close-gui/web/tests/*.test.js`: **63 passed, 0 failed**.
- Script tests `python3 -m unittest discover -s scripts/tests -p 'test_*.py'`: **96 OK**.
- Static gates, all 0 mismatches: platform-audit (197 hits, 0 unguarded), local-only-audit (107 surfaces, 0), workflow-audit (10 files / 15 jobs, 0), brand-check (129 allowlisted, 0 outside), i18n-docs-check (39 pairs, 0; retired in v5.3.1, replaced by `scripts/english-only-check.py`), map-check (13 crates, 84 tools, 215 path refs, 0 missing), doc-claims (0), check-release-config OK, check-pin 0.
- Neutral source archive: `scripts/package-source.sh` + `scripts/verify-source-package.py` — **PASS**, 1402 entries, 9 dependency fill-ins, gate1 10 macOS-only cfg arms (3 allowlisted), gate2 87 legacy sandbox hits (0 allowlisted); result in `source-verify.json`.
- Packaged-artifact QA on the final DMG build (`build-info git_hash 520236e`, `git_dirty clean`, built 2026-12-28T12:50:10Z), evidence in `qa-screenshots/` and `logs/`:
  - CLI E2E with no GUI and no runtime.json (loopback scripted provider): 17/17 checks — version 5.1.0, English-only help and under `CLOSE_LANG=zh`, `close close --new ... --wait`, second-process Close item/task/session, `close super` land, `close mission list/show/read/events/promotions`.
  - CLI TUI real PTY: 20/20 (true-order live + expanded, Ctrl+C after tool and mid-stream committed once in screen and DB, multi-line/CJK/special paste, 136x62 <-> 70x30 resize, clean exit) and 7/7 for thinking stream, folded live summary, narration and expanded activity sections (English-only under zh locale env).
  - GUI real Chrome over CDP against the packaged app server: 18/18 (v5.1.0, no Beta, live thinking fade, live folded summary counts, auto-fold, no live fragment after completion, two narration notes, click expand, reload keeps expand and reconciles the key, English switch + English act.* templates); 7/7 (new-task menu, Close rail task done, no Beta); 12/12 (Atelier mission list with landed/paused/legacy localized statuses, contract card, budget bars, receipt check output, Escape closes); 2/2 English mission view.
- Installed app: `/Applications/Close Agent.app` 5.1.0 installed directly from the final DMG with `ditto`; `codesign --verify --deep --strict` OK; Info.plist 5.1.0; build-info `git_hash 520236e`, `git_dirty clean`; installed `close-app` sha256 `93d6e90ac99384916142e78626e72bc47a7f625b4f9ad597767e8f9d225fc339` and bundled `close` sha256 `c060664166b06a154d9be1e1ed29cd7be8a0fa9829d5d40c5d2ade8562847048` match the DMG copies; bundled CLI reports `close 5.1.0`; `~/.close-code/config.toml` sha256 `240467ff998f53b35431ad489473fded9a3ef2ed5f49aefae451fee66ee97a56` unchanged; the 4.5.0 and 5.0.0 delivery directories were not written to.
- Defects found during active QA and fixed before packaging: mission panel keydown without the shared IME guard (`v311_ime_shortcuts`), missing en/zh labels for the new kernel statuses paused/stopped/legacy/planned, expanded activity blocks splitting one contiguous tool batch into repeated same-class headings (restored batch grouping while keeping thinking as the ordering separator), missing CLI-parity table entries for the two new GUI API routes, and missing new Atelier fields in test fixtures. A clean full rerun after those fixes is the 379-block / 0-failed run above.

## 7. Known gaps in 5.1.0

- Parallel Artisan turns are joined before verification/Inspector/repair/landing; two separate driver processes driving the same mission concurrently are not supported (best-effort per-mission lock with a 30 s stale window).
- `--stop` releases leases and records the stop in the ledger but does not signal a different live `close super` process.
- `--slice-tokens` is frozen at commission time; legacy bridging hooks `close_plan` only; rollback restores land-time post-attempt contents and cannot reconstruct files the Artisan deleted.
- The packaged QA used the loopback scripted provider (no external model service); Linux/Windows executables and DMG ZIP/universal ZIP are intentionally not part of the 5.1.0 delivery scope.

