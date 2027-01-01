# Close Agent 5.1.1

Release date: 2026-12-29. This release renames the organization to **NullVektor**,
promotes **Atelier** to the formal local autonomy/orchestration mode and retires
the legacy Close conversation mode from the GUI, fixes two regressions found
while swapping the mode, and bumps every version surface to 5.1.1. No cloud
account, cloud service or provider-specific adaptation is added; all state
stays local.

## 1. Organization renamed to NullVektor

The organization's previous name was already in use by another organization /
partner, so the organization formally renamed itself to **NullVektor**. Every
tracked source, documentation, licence, EULA, manifest and metadata file was
updated; the previous organization name has zero occurrences in the tree and in
the neutral source archive.

- Added `NOTICE.md` (English) explaining the name collision and the rename, and
  an **Organization** section in `README.md`.
- Updated `Cargo.toml` authors, `LICENSE`, `LICENSE-MIT`, `LICENSE-APACHE`,
  `GOVERNANCE.md`, `TRADEMARK.md`, `CONTRIBUTING.md` / `CONTRIBUTING.zh.md`,
  `close-app/licenses/EULA.rtf`, `close-app/tauri.conf.json` bundle copyright,
  historical changelog attributions, and the `README.md` copyright lines.
- New commits after this rename are authored with `user.name = NullVektor`.
  Git history was not rewritten; older commits keep their recorded author.

## 2. Atelier promoted; legacy Close mode disabled in the GUI

- **GUI entry**: the sidebar entry is **Atelier** (`data-entry="atelier"`, label `Atelier` in both dictionaries) and opens the Atelier mission workspace
  (`close-missions.js`). The new-task menu offers **Atelier** instead of the old
  Close conversation option. The old Close list tab, the Close new-task option,
  the Close list creation route call and the Close task rail are retired from
  the product page.
- **Mode switch**: `close-missions.js` sets
  `CloseAtelierMode.legacyCloseEnabled = false` in the product page;
  `close-rail.js` checks that switch in `setSession` and `refresh`, so the
  legacy rail/host contract stays dormant. Isolated rail unit harnesses that do
  not load the Atelier module keep their historical default.
- **Copy/i18n**: all user-visible Close-mode strings in both dictionaries now
  name Atelier (sidebar entry, new-task menu, Close title/rail/hero/empty
  states, Chinese and English); existing key names are kept for compatibility.
- **CLI/help**: `close super` and `close mission` are labelled Atelier (formal
  local autonomy and orchestration); `close close` and `close item` remain
  callable as legacy compatibility shims and are labelled as such. The
  orchestrator prompt identity is Atelier ("# Atelier — the local orchestrator",
  "You are Atelier"). Wire markers such as `[Close item]` and
  `[Close system notice]` are kept unchanged so existing sessions and
  persistence stay readable.
- **Docs/atlas**: `README.md`, `AGENT_ATLAS.md`, `docs/USER_MANUAL.md`,
  `docs/ATELIER.md`, `docs/cli/reference.md` / `.zh.md`,
  `docs/glossary.md` / `.zh.md`, `docs/subsystems/close-mode.md` / `.zh.md`
  and `docs/README.md` describe Atelier as the formal mode and the legacy Close
  mode as retired in the GUI. Bilingual pairing records were refreshed.

### CLI parity with the GUI Atelier workspace

The dedicated CLI (English-only) now covers the same Atelier operations as the
GUI workspace, without any GUI process:

- `close mission new "<goal>" --contracts spec.json [--workspace DIR]`
  (aliases `create` / `commission`; `--contracts -` reads stdin) creates a
  mission with explicit frozen contract cards through the kernel
  (`--max-tokens`, `--max-checks`, `--wall-secs`, `--json`). `close super
  "<goal>"` resumes that active mission and forges its contracts.
- `close mission dag <id> [--json]` shows the contract DAG: dependency depth
  indentation, deps, status, risk tier, attempts and block reasons.
- `close mission deliverables <id> [--json]` shows results and deliverables
  per contract: changed files, artifacts, checks (pass/fail/exit code), witness
  count, attempts, block/rollback reasons, plus budget and token/check usage.
- `close mission approve <id> <contract> --tier L0..L4 [--by NAME]` records a
  risk-tier approval in the ledger before `close super` forges the contract
  (parity with `close super --approve-risk` / `--yes`).
- `close mission show <id>` human output now prints the full mission view:
  status, workspace, budget, contract DAG (deps, risk, approvals, blocks,
  changed files, checks, witnesses, tokens), witnesses, receipts with check
  output and artifacts, approvals, blocks and memory proposals. `--json` keeps
  every machine field.
- Parity matrix and verification record: `docs/CLI-GUI-PARITY-5.1.1.md`;
  regression test `close-cli/tests/v511_cli_parity.rs` drives the real binary
  in an isolated data root (English-only under a Chinese locale environment).

## 3. Defects found and fixed

1. **Legacy Close session reload loop**: with the Close list tab removed and
   the sidebar filter fixed to ordinary chats, `afterSessionLoad` still
   switched the filter to "close" whenever the open conversation had kind
   `close` / `close_task`, which re-entered `setKindFilter` and reloaded
   forever. Fixed in `close-gui/web/app-tools.js`: a legacy Close session now
   renders the chat list in place without flipping kind. Regression:
   `close-gui/tests/v511_atelier_mode.rs`
   (`viewing_a_legacy_close_session_never_flips_the_list_into_a_reload_loop`,
   executed with `boa_engine`).
2. **Dangling `SidebarIA.openClose` caller**: after the Close entry was removed
   from `sidebar-ia.js`, `openCloseList()` in `app-sessions.js` still called
   `SidebarIA.openClose(true)` and would throw a TypeError if any legacy caller
   reached it. It now delegates to the Atelier workspace
   (`CloseMissions.open()`); no GUI path creates a legacy Close conversation.
   Covered by `v511_atelier_mode.rs` and the updated
   `v312_close_mode_deep.rs` section 11 contract.
3. **CLI root help exceeded the 66-line style contract**: adding the new Atelier
   mission help labels wrapped two root-help lines past the budget
   (`style_contract::help_is_decorated_but_still_parseable` failed with
   68 > 66). The root `super` / `mission` / legacy Close descriptions were
   shortened without removing any command or flag; all 13 style-contract tests
   pass again.

## 4. Product-decision test updates

No test was deleted, ignored or weakened. Four suites that pinned the retired
Close-mode product decision were updated to assert the new Atelier contract with
the same or stronger assertions:

- `close-gui/tests/v140_items_sidebar.rs`: the sidebar entry id is `atelier`
  and opens the mission workspace; the old `/api/close/session` requirement is
  replaced by the Atelier entry assertion.
- `close-gui/tests/v170_tool_group_rail.rs`: the sidebar label assertions now
  expect the Atelier entry labels in both languages.
- `close-gui/tests/v312_close_mode_deep.rs` (section 11): asserts the legacy
  Close list path is gone, the Atelier entry/option exist, and no GUI source
  creates legacy Close conversations.
- `close-gui/tests/v400_qa_defects.rs`: the sidebar language-switch harness
  expects the `atelier` entry labels in both languages.
- New suite `close-gui/tests/v511_atelier_mode.rs` pins the Atelier entry,
  retired Close entries, rail mode switch and the reload-loop fix.

## 5. Version bump and verification

Every version surface is at 5.1.1: workspace and crate manifests,
`Cargo.lock`, `CORE_VERSION`, `close-app/tauri.conf.json`,
`build/runtime-manifest.toml`, `build/runtime-lock/*.json`, `COMMIT.txt`,
SDKs, the example plugin, `tools/sfx`, `docs/ARCHITECTURE.md`,
`AGENT_ATLAS.md`, and this changelog. The prompt snapshot hashes in
`close-core/tests/v110_prompt_pack.rs` were re-recorded for the
`CORE_VERSION` header change alone (5.1.0 -> 5.1.1): wire 1
`0x6bca_af22_b6eb_0724`, wire 2 `0x8576_5430_6d26_3e60`, local
`0xf739_7874_8e40_df34`. No prompt text, tool description or assertion moved.

### Verification record (final, 2026-12-29)

- **Isolated full workspace test** on commit `faa1e31` (`CLOSE_CODE_HOME` /
  `CLOSE_CODE_DATA_DIR` at empty ASCII directories, `CLOSE_CODE_KEYRING=memory`,
  independent target directory, `cargo test --workspace --no-fail-fast --
  --test-threads=1`): **381 test result blocks, 6118 passed, 0 failed, 6
  ignored** (the six pre-existing ignored tests; none added). `logs/workspace-test.log`.
- **Targeted suites** (all 0 failed): `v511_cli_parity`, `v510_atelier_e2e`
  (9), `v500_super` (4), `v500_cli_close` (9), `v300_cli_parity` (9),
  `v420_cli_gui_parity` (15), `style_contract` (13), `v320_cli_i18n` (1),
  `v511_atelier_mode` (3), `v140_items_sidebar`, `v140_todo_scope`,
  `v170_tool_group_rail`, `v312_close_mode_deep`, `v400_qa_defects` (16),
  `v402_close_mode`, `v402_close_jitter`, `v430_close_pause`,
  `v161_close_notify`, `v510_mission_view`, `model_surface_english`,
  `v313_copy_i18n`, `v110_prompt_pack` (7), close-core atelier unit tests (14).
- **Frontend** `node --test close-gui/web/tests/*.test.js`: **63 passed, 0
  failed**. **Script tests** `python3 -m unittest discover -s scripts/tests -p
  'test_*.py'`: **96 OK**.
- **Static gates, all 0 mismatches**: platform-audit (197 hits, 0 unguarded),
  local-only-audit (107 surfaces, 0), workflow-audit (10 files / 15 jobs, 0),
  brand-check (129 allowlisted, 0 outside), i18n-docs-check (39 pairs, 0; retired
  in v5.3.1, replaced by `scripts/english-only-check.py`), map-check (13 crates, 84 tools, 218 path refs, 0 missing), doc-claims (0),
  check-release-config OK, check-pin (3 pinned, 0 unpinned, 0 problems for
  macos-aarch64).
- **Neutral source archive**: `scripts/package-source.sh` +
  `scripts/verify-source-package.py` — **PASS**, 1407 entries, 9 dependency
  fill-in points, gate1 10 macOS-only cfg arms (3 allowlisted), gate2 87 legacy
  sandbox hits (0 allowlisted); result in `source-verify.json`. Extracted
  archive scan: previous organization names 0, interim name 0, personal paths
  0, CJK public markdown/yaml 0, `NOTICE.md` present; largest source file 5057
  lines (< 10000).
- **Packaged-artifact QA** on the final build (`build-info` version 5.1.1,
  `git_hash faa1e31`, `git_dirty clean`, built 2026-12-29T04:59:36Z, target
  aarch64-apple-darwin), evidence in `qa-screenshots/` and `logs/`:
  - Packaged CLI QA (no GUI, no runtime.json, scripted loopback provider):
    **24/24 PASS** — version 5.1.1, English-only help naming Atelier and
    marking legacy Close shims, legacy `close close` compatibility shim,
    `close super` landing, `mission list/show/read/events/promotions`, plus
    the new parity surface: `mission dag`, `mission deliverables` (landed
    checks), rich human `mission show`, `mission new` explicit contracts,
    `mission approve`, approved tier visible in show, English-only output
    under a Chinese locale environment.
  - GUI QA with real Chrome over CDP against the packaged app: Atelier entry
    **14/14** (sidebar Atelier entry label/title/aria, legacy Close entry/tab/
    option absent, new-task menu offers Atelier, no old Close list labels,
    legacy rail/toggle dormant, entry opens mission workspace, list renders,
    detail shows contract/receipt/budget, Escape closes, entry re-opens, mode
    stays off while chatting); mission workspace zh **14/14** and en **3/3**
    (localized statuses, contract card, budget bars, receipt check output,
    English labels and details).
  - CLI screenshots rendered from real packaged output: `07-cli-help-5.1.1.png`,
    `08-cli-super-help-5.1.1.png`, `09-cli-mission-help-5.1.1.png`.
- **Installed app**: `/Applications/Close Agent.app` 5.1.1 installed from the
  final DMG with `ditto` after stopping running instances;
  `codesign --verify --deep --strict` OK (adhoc); Info.plist 5.1.1;
  build-info version 5.1.1, `git_hash faa1e31`, `git_dirty clean`; installed
  `close-app` sha256 `042dd1b5a576e210ddbdb8226e5cd72e052cd64dea27adf4e98770b699565fb9`
  and bundled `close` sha256 `663a629e93812751cd1989ab200df40d1d892d06a079f8f0fefbd648fe1f6205`;
  bundled CLI reports `close 5.1.1`; `~/.close-code/config.toml` sha256
  `240467ff998f53b35431ad489473fded9a3ef2ed5f49aefae451fee66ee97a56` unchanged;
  delivery directories for earlier releases were not written to.
- **QA harness notes** (not product defects): the English mission-workspace
  script now waits for the intentional 1.5 s + 0.64 s cold-start splash to clear
  before clicking, and the legacy seed invocation uses `close close` as the
  single subcommand. The product itself required no change for either.

## 6. Known limits

- Legacy Close mode is hidden in the GUI and only reachable through the
  compatibility CLI shims; those shims are not a supported product workflow and
  will be removed after migration.
- Atelier parallelism overlaps concurrent Artisan turns only; verification,
  Inspector, repair and landing run deterministically after join, and two driver
  processes driving the same mission concurrently are unsupported.
- Package signing remains ad-hoc; release manifests are Ed25519-signed with the
  local update key. Linux/Windows executables and DMG ZIP are not part of this
  delivery scope.
