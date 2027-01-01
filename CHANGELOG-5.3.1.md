# Close Agent 5.3.1 release record

Release 5.3.1 is a stability and fit-and-finish release on top of 5.3.0. It
closes the Linux sandbox experience defects found on a real ARM64 Ubuntu
machine, repairs four legacy review defects and a context-compaction history
loss, removes the 24-hour turn deadline ceiling, adds Cruise Mode (a
model-stop-aware auto-continuation mode with pause and resume), makes the whole
project English-only with a replaceable dictionary interface, ships eight
local-first features from the capability study, and adds cross-platform build
scripts with real Linux and Windows CLI packages.

Everything in this record is ASCII English. No vendor, competitor or personal
path is named.

## 1. Linux sandbox experience (terminal first)

The Linux terminal is the primary front end. A real Ubuntu ARM64 test machine
without a secret service exposed five defects; all five are fixed.

- **Keychain / secret service unavailable degrades silently.** The secret store
  is probed once per process (bounded 800 ms) and the result is cached. When no
  secret service exists, provider keys stay in `config.toml` (mode 0600), one
  info line is logged once instead of a flood of ERROR lines on every save, and
  the migration path refuses with a readable reason. The GUI keyring endpoint
  reports `available`, the security panel shows
  "OS keychain unavailable - keys stay in config.toml (mode 0600)" and disables
  the migrate/retry controls.
- **Approval fast path and judge fallback cache.** The safety gate consults the
  deterministic command table first (`table_allows`: read-only, cheap-low,
  dev-command, local-mutation) instead of paying a 2-second judge timeout on
  every harmless call. A judge timeout is cached per call signature (bounded
  256 entries), the timeout log line drops to debug, the danger tier no longer
  opens an approval card for an unclassified timeout, the approval card shows
  the command text (160 characters, not raw JSON), and the path containment
  check requires an absolute cwd root (a relative "." is no longer treated as
  the filesystem root).
- **Streaming open retry.** A failed stream open retries once (400 ms backoff,
  classified transport errors, respecting Stop) before any non-streaming
  fallback. `CLOSE_STREAM_OPEN_TIMEOUT_SECS` raises the open window (floor
  30 seconds). Transient model request failures keep their existing backoff
  retry.
- **Terminal-GUI parity.** `/models list|add|set|use|remove` writes
  `config.toml` (0600, keys never echoed) and persists `active_profile` on
  every switch; a profile added in a running session is reloaded by the worker.
  The welcome card shows a model setup hint when no model is configured.
  `/archive on|off` writes the shared session column. `/panels` opens a
  navigable panel list (j/k/Enter, 30 entries from one data source; `/panels
  map` still prints the table). `/copy [n]` emits OSC 52 (60 KB cap, cut on a
  character boundary); pasting a file path becomes an @ reference; the mouse
  wheel scrolls the transcript (capture restored on exit); turn errors show as
  a visible toast below the composer.
- **Landlock and shell fixes.** Landlock grants file-type entries file
  permission bits only, fixing exit 22 on `/dev/null`; on POSIX `run_shell`
  prefers bash when present (dash has no brace expansion) and falls back to sh;
  the escalation validator accepts a call that carries only a justification.
- **A failed turn keeps its transcript.** The agent publishes the partial turn
  transcript on the error path (`last_turn_transcript`), and the terminal
  worker merges it into history by common prefix. "Continue" after a provider
  failure now resumes from the work already done instead of starting empty.
  The task list is kept on a failed turn the same way it is kept on a completed
  or cancelled turn.

## 2. Legacy defects from the 5.2.2 review

- **B-04 (settings clobbered the sandbox tier).** The security settings page
  no longer writes the untrusted-downgrade hint value back into the persisted
  sandbox control, and the shell sends `sandbox` on save only when the user
  actually changed the dropdown (dirty flag, reset on apply).
- **B-05 (short reply treated as no output).** The no-progress guard counts a
  turn as silent only when it produced zero characters (`chars == 0`), not
  fewer than 80. Two consecutive short visible replies without a completion
  marker close as a normal answer instead of sending contradictory nudges; a
  tool call resets the counter.
- **B-06 (`[turn-outcome]` injected as history summary).** Prior compaction
  summary extraction explicitly excludes `[turn-outcome]` rows.
- **B-14 (auto title blocked turn end).** Title generation moved after turn
  close into a background task with an independent 8-second timeout.
- **Context compaction no longer clears history at 97 percent.** The old
  clear-history / 800-character summary / RAG block is removed. The full
  history stays; the existing token-budget compaction takes over, and only a
  log line and status text record the threshold crossing.
- **GUI top bar reads the serving profile.** Context window, budget, wire and
  prompt resolve through `Config::for_provider` for the profile serving the
  turn, so switching models updates the top bar with the real values.
- **`close_stop` stops the Atelier mission.** The stop tool stops the
  conversation's Atelier mission in the shared tool surface, so one stop works
  from the terminal and the desktop alike; the CLI wrapper is removed. The
  turn session's thread bridge is registered so a stop issued on a tool thread
  still knows its owning session.

## 3. Turn deadline: no 24-hour ceiling

The `MAX_TURN_SECS_CAP` ceiling is removed from core configuration, CLI and
HTTP validation, and the desktop input no longer clamps at 1440 minutes.
Values above 24 hours (for example 86401, 604800, 31536000) are accepted.
`max_turn_secs = 0` disables the per-turn deadline. The per-turn deadline is a
round boundary for Cruise Mode, not a chain killer (see section 4).

## 4. Cruise Mode (auto-continuation)

Cruise Mode is a runtime-level auto-continuation switch on a conversation. It
is not a prompt instruction, not a provider branch, and adds nothing to the
system prompt, tool list or wire contract, so every model and provider behaves
the same way. The continuation input is the neutral user message `Continue`,
stored as an ordinary user row.

- **Model-stop-aware state machine** (`close-core/src/cruise.rs`):
  - Completed terminal -> stop, `completed`; mode stays on.
  - Waiting for the user (NeedsInput with a visible reply) -> pause,
    `awaiting_user`; mode stays on.
  - Blocked terminal -> pause, `blocked`.
  - User stop -> pause, `cancelled`.
  - Failed terminal -> pause, `failed`.
  - Per-turn wall clock -> continue in a fresh round when the round made
    observable progress, otherwise pause, `time_limit`.
  - Unanswered (NeedsInput without a visible reply, capped or truncated) ->
    continue one round, subject to guardrails.
  - Open checklist items or an unresolved mission never force a continuation;
    they are reported in the completion note while the model's decision to stop
    is respected.
  - `classify_ending` and `decide_round` are the shared decision entry points;
    `AgentOutcome.progress` (a real file change, a command with output or a
    changed exit code, a result not seen earlier in the turn; repeated
    identical failures are not progress) drives the stall guardrail.
- **Pause and resume.** Stopping a round pauses the chain while the mode stays
  on. `/cruise resume` (or the GUI Resume button) starts a fresh chain with
  fresh guard counters and opens a round with `Continue`. A real user message
  also starts a fresh chain. Only `/cruise off` (or the GUI Turn off) disables
  the mode.
- **No wall-clock cap.** There is no time limit on a chain and no 24-hour
  ceiling. Every continuation round is a new turn with its own deadline.
- **Configurable guardrails** (`[tools]` in `config.toml`, `0` disables):
  `cruise_max_rounds` default 200, `cruise_max_stalls` default 3,
  `cruise_token_budget` default 5,000,000 prompt + completion tokens. Each
  stop is a sentence naming the configured numbers.
- **CLI / TUI.** `/cruise [on|off|pause|resume|status]` is in the command
  table with completion; the status bar shows `cruise` and `cruise paused`;
  `/cruise status` prints switch, chain state, stop reason, round counters,
  tokens, elapsed seconds and the limits in force. Esc, Ctrl+C, `/stop` and
  typing `stop` cancel the round in flight and pause the chain. A control
  command queued during a chain pauses the chain at the next round boundary and
  runs immediately. `/cruise off` cancels the running round, disables the mode
  and clears the chain record; stale events after off are ignored.
- **Desktop GUI.** A Cruise button sits beside Send with four phases:
  `off`, `on` (armed), `cruising` (pulsing dot), `paused`. The status
  line carries the state sentence, round and usage, with Stop, Resume and Turn
  off controls. Routes: `GET /api/sessions/{id}/cruise` and
  `POST /api/sessions/{id}/cruise` (legacy `enabled` boolean or `action`
  on/off/pause/resume). Events: `cruise_state_changed`, `cruise_continued`,
  `cruise_completed`, plus the Cruise off event. Stopping one conversation
  pauses only that chain; the global Stop does not disturb other
  conversations' armed modes.
- **Shared SQLite persistence.** The mode flag lives on `sessions.cruise`;
  chain state (state, stop reason, rounds, stalls, tokens, elapsed time, note)
  lives in the shared `cruise_chains` table read and written by both front
  ends. A chain left `running` when the process ended is recovered as paused
  with reason `interrupted`, never auto-continued after a restart.
- **Research basis (read-only study).** The design follows a read-only study of
  a public reference agent's persistent-goal mode (source revision
  `cfbdbdcc`): user interrupts pause the goal rather than discarding it;
  model-declared completion or blocking stops continuation; repeated
  no-activity rounds (three) block the loop; token budget and counters are
  persisted in SQLite; there is no fixed 24-hour ceiling; the continuation is
  started by the host at an idle boundary only, never by interrupting a running
  turn. Cruise Mode differs by keeping the wire contract untouched: no goal
  tools are added, and the model's own stop decision (Completed, NeedsInput,
  Blocked) is the primary signal.
- **Docs.** `docs/v3/CRUISE.md` describes switch, stop gestures, decision
  table, guardrails, HTTP/events, four UI phases and tests.

## 5. English-only tree and the replaceable dictionary interface

- **One built-in language: English.** The whole tracked tree is ASCII English:
  `scripts/english-only-check.py` scans 1,317 files with 0 offenders. Built-in
  multi-language assets (`i18n-*.js`, `i18n-switch.js`), `*.zh.md` and
  `*.i18n.yaml` files are removed, and the bilingual-docs workflow and its gate
  are retired. Test fixtures that verify non-Latin handling build their strings
  at runtime from code-point escapes.
- **Replaceable dictionary schema v1** (`docs/i18n.md`): a dictionary is a
  JSON file with `schema` (1), `locale`, `name`, `fallback` and `strings`.
  It overlays the built-in English catalogue; a missing key falls back to
  English; `{name}` placeholders are substituted in a single pass and unknown
  placeholders stay visible. The product rejects invalid JSON, a wrong schema
  version, empty keys or values, reserved keys (`__proto__`, `constructor`,
  `prototype`), control characters in keys, files over 4 MiB, more than 50,000
  keys, keys over 128 bytes or values over 16 KiB, with a readable reason, and
  keeps English on refusal.
- **Built-in catalogues and store.** `close-gui/web/lang/en.json` (1,807 keys)
  and `close-cli/src/i18n/en.json` (95 keys); imported dictionaries live under
  `<config root>/i18n/`; `CLOSE_I18N_FILE` overrides the active file.
- **Parity entry points.** CLI `close lang status|list|export|import|use|reset`;
  TUI `/language status|list|export|import|use|reset`; GUI Settings language
  panel with `/api/i18n/status|bootstrap|export|import|activate|reset`
  (`language-panel.js` registered and served).
- **Supporting changes.** The CLI help line budget moved 66 -> 68 for the new
  command; retired i18n gate references were removed; `PACKAGING.md` was
  restored in English.

## 6. Eight local-first features from the capability study

### T03 - MCP tool disclosure by budget

- The MCP tool pool is estimated in tokens (name + description + schema) and
  inlined while it fits the threshold; an over-budget pool is withheld and
  reachable through `tool_search` and the new `mcp_invoke` tool.
- Threshold: `min(budget_tokens, threshold_pct * context_window)`. Defaults:
  `mcp_disclosure_budget_tokens = 10000` (tightened from 27,500) and
  `mcp_disclosure_threshold_pct = 0.15`. With an unknown context window the
  absolute budget applies alone; `27500` restores the old ceiling.
- Measured with a representative tool (184 estimated tokens, 736 wire chars):
  a 10-tool pool is 1,840 tokens / 7,360 chars; a 50-tool pool is 9,200 tokens
  / 36,800 chars; at 10,000 tokens up to 54 such tools fit inline (39,744
  chars), at 27,500 up to 149 fit (109,713 chars).
- Configuration: `mcp_disclosure` (`auto` | `inline` | `defer`),
  `mcp_disclosure_budget_tokens`, `mcp_disclosure_threshold_pct`,
  `mcp_disclosure_inline` (names always inlined).

### T06 - Local archive of oversized tool outputs

- `<data>/tool-outputs/<tool>-<call>-<sha8>.txt`, content-addressed and
  deterministic. The live truncation path and the compaction pruner both write
  the full text and keep a short summary plus the archive path in the
  conversation.
- Read-only tools (for example `read_file`, `grep_files`) may read
  `<data>/tool-outputs/` without an approval prompt; writes and deletes there
  stay blocked.
- Sensitive tools listed in `tool_output_sensitive_tools` are never written to
  disk by either path (preview only). Switches: `tool_output_archive`,
  `tool_output_archive_min_bytes` (default 16,384).

### T07 - Approval card: remember, keyboard, risk explanation

- A local approval rule table (`approval_memory.rs`: atomic, bounded, explicit
  scopes) is consulted after hand-written rules and before the card; safety
  gates still run. Remembered commands match by exact-normalised equality
  (append/redirect/substitution forms are covered by regression tests).
- `safety::risk_explanation` gives one sentence per risk class, carried in the
  approval view.
- TUI: Enter approves, `a` approves and remembers, y/n/Esc/Ctrl+C unchanged,
  the explanation is shown on the card. GUI: remember checkbox on the card and
  the floating card, `/api/approve` accepts `remember`, Enter allows and Esc
  denies with IME guard and focus checks, explanation shown.

### T08 - Credential masking

- Core scanner covers 25 prefixed formats, PEM blocks, URL passwords, Bearer
  tokens, named assignments; placeholders are excluded; the mask keeps the
  same length.
- TUI masks transcript user/assistant/system lines, streaming replies,
  narration, tool rows and `/mcp` URLs by default; `/reveal` toggles reveal
  for the session. Stored messages and model input are never changed.
- CLI masks `providers`, `models list`, `settings show` base/search URLs and
  keys; `settings show --reveal` shows them; MCP error lines are masked.
- GUI `local_ux.js` carries the same rule table as core (the web test parses
  the core table and compares all 25 entries): user bubbles (live and history),
  system lines, MCP server URLs and error lines are masked; header env values
  are names only; a Reveal control restores the text on screen; Copy copies
  the original raw text; the settings key placeholder stays masked.

### T09 - Cross-session reference and Quote

- Core `session_reference.rs`: `@session:<id>` grammar, bounded
  `max_bytes` / `max_messages`, read-only snapshot marked untrusted, an
  unknown id is left untouched.
- TUI expands `@session:` at send time through the shared session store; Tab
  completes ids from local conversations. GUI `session_ref.js` opens a local
  session menu on `@`, filters as you type and inserts `@session:<id>`; the
  server expands the mention before queueing the turn. Selecting text in a
  message offers Quote, which appends a Markdown blockquote to the composer;
  user bubbles render `> ` lines as a quoted block.

### T10 - User-visible git worktrees

- Model tools `enter_worktree` / `exit_worktree`; terminal `/worktree
  [enter <name> | exit]` with a status-bar segment; CLI `close worktree
  list/new/status/remove`, `close ask --worktree`, `close session new
  --worktree`; GUI `/api/worktree*`, `POST /api/sessions?worktree=<name>`
  and a top-bar worktree chip. Leaving reports the diff and never merges and
  never deletes.
- Pool: `<repo>/.agents/worktrees/<name>` (repository-local, an ordinary
  workspace path for the safety classifier and the sandbox), added to
  `.git/info/exclude` so the main checkout's `git status` stays clean.
- Path guard: a name is one plain directory component (`/`, `\`, `.`,
  `..` refused); the resolved path must stay inside the pool; an existing
  directory is reused only when it is a registered worktree of the same
  repository.
- Known boundary: the session-to-worktree pointer is process memory only. A
  conversation created with a worktree records the worktree path as its working
  directory, so its tools keep working after a restart; the chip and
  `exit_worktree` require entering the existing worktree again after a restart.

### T11 - Sub-agent tree control

- Four model tools over a long-lived in-process registry: `list_agents`,
  `send_message`, `wait_agent`, `interrupt_agent`. Short public ids, a
  steering inbox claimed at step boundaries, a cooperative cancel flag shared
  with restarted rounds, a reply queue for waiting, and a restart round when a
  finished child receives a message. A spawned worker registers and finishes
  its handle.
- GUI: `GET /api/agents`, `POST /api/agents/send`, `/wait`, `/interrupt`,
  plus Message and Stop buttons for running children in the sub-agent list.
  These handles are process-local; the CLI/TUI entry is the same four model
  tools in the owning process.

### T12 - TUI draft persistence and crash recovery

- `tui/draft.rs`: one JSON file per session under the local data root,
  atomic temp-and-rename, 256 KiB cap cut on a character boundary, an empty
  draft deletes the file, a malformed file is an error that is never fatal.
- Drafts are saved on idle ticks, card yield, cancel, submit and session
  switch; restored at startup and on session switch; cleared after send or
  cancel.

### Prompt budget after the new tools

Seven new built-in tools (`mcp_invoke`, `enter_worktree`, `exit_worktree`,
`list_agents`, `send_message`, `wait_agent`, `interrupt_agent`) raise the
exposed built-in surface from 61 to 68 and the shared surface from 79 to 86
(registered built-ins 84 to 91). The ceilings were re-recorded from measured
content:

| Surface | 5.3.0 reference | 5.3.1 measured | 5.3.1 ceiling |
| --- | --- | --- | --- |
| close-core prompt chars | 12,500 | 12,655 | 12,800 |
| close-core wire tool docs chars | 34,366 | 35,995 | 36,800 |
| close-core real per-request chars | 19,431 | 18,539 | 20,500 |
| GUI prompt chars | 14,000 | 12,567 | 14,000 |
| GUI wire tool docs chars | 42,769 | 43,919 | 44,500 |
| GUI real per-request chars | 21,254 | 18,451 | 22,000 |

The 7,000-token static-prefix ceiling is unchanged (core 6,179, GUI 6,150).

## 7. Cross-platform adaptation and build scripts

- **B-08 portable sandbox provider seam.** Targets that are neither unix nor
  windows get a fail-closed portable provider with the exact public API of the
  real seam. The standalone seam compiles for wasm32-wasip1; the workspace
  dependency tree still blocks a full wasm build (a seam check, not wasm
  enablement).
- **B-09 `close app` on Linux and Windows.** The optional desktop front end is
  resolved from `CLOSE_APP_BIN`, beside the CLI, or on PATH; the CLI and TUI
  never require it. `close doctor` reports per-platform state, marks the GUI
  optional and adds a `platform` field to JSON.
- **B-10 workspace default members.** Plain `cargo build`, `check` and
  `test` never pull the Tauri shell (and its GTK/WebKit system libraries on
  Linux). `close-app` keeps a single Tauri declaration with
  `macos-private-api` (the build tool rejects a split declaration; the feature
  toggles an empty cfg gate and carries no macOS-only dependency).
- **B-11 Linux PATH installation.** A user-local `~/.local/bin/close` shim
  plus a `~/.profile` PATH block (macOS keeps the `.zprofile` bundle shim;
  Windows PATH belongs to the installer). Doctor hints and ok criteria are
  per-platform.
- **Update asset row.** `docs/release-format.toml` gains the
  `linux-aarch64` update-asset row.
- **Cross-build scripts.**
  - `scripts/build-cross-cli.sh <linux-x86_64|linux-aarch64|windows-x86_64|all>`:
    builds `close` and `close-mcp` with `cargo zigbuild --locked`; checks
    rust-std presence through the sysroot; resolves zig from PATH, `ZIG_BIN`
    or the ziglang Python package; verifies each binary header before
    reporting.
  - `scripts/package-cli-release.sh`: produces the Linux `.tar.gz` and
    `.deb` (dpkg-deb when available, otherwise the stdlib `make-deb.py`) and
    the Windows `.zip`, plus `SHA256SUMS`. Reproducible under
    `SOURCE_DATE_EPOCH`: fixed staged mtimes, sorted tar entries, `gzip -n`,
    `--no-xattrs`, fixed zip timestamps, epoch-derived `build-info.json`,
    fixed gzip header mtime 0 in the deb builder.
  - `scripts/verify-binary-arch.py`: reads ELF and PE headers, fails on a wrong
    machine type, a 32-bit ELF, a non-executable header or a truncated header.

## 8. Repository housekeeping

- **`GOVERNANCE.md`**: the fixed weekly release and feedback cadence is
  deleted.
- **Front-end split**: the approval prompt subsystem moved out of
  `app-chat.js` into `approval_float.js` (414 lines; registered in
  `EMBEDDED_ASSETS`, script tag in `index.html`, test harnesses updated).
  `app-chat.js` is back under the 4,000-line budget (3,863 lines), and the
  front-end split tests pass without relaxing the assertion.
- The branch changelog `docs/CHANGELOG-5.3.1-local-core.md` is merged into
  this record.

## 9. Tests and gates

- Workspace tests at merge: 7,676 passed; the three front-end split failures
  (over-budget `app-chat.js`) were fixed by the genuine split above and the
  affected suites pass.
- Front-end node suites: 18 files pass (including `approval_remember`,
  `local_ux`, `cruise`).
- Static gates: `english-only-check.py` 0 offenders; `platform-audit.py`
  0 unguarded; `local-only-audit.py` 0 violations; `brand-check.py` 0
  outside allowlist; `map-check.py` 0 mismatches; `workflow-audit.py` and
  `doc-claims.py` 0 problems; `scripts/tests` unittest suite passes.
- Version gates: `version_tests` 5/5 and `build_config` 10/10 after the
  5.3.1 bump.
- Rewritten test expectations (kept honest, each listed):
  - `agent/tests/loop_cases.rs::never_done_runs_to_max_steps_with_visible_wrapup`:
    the stub text was lengthened above the new "visible reply" threshold so the
    test still checks that a long reply without a completion marker does not
    converge early; the old 80-character "no output" rule it encoded is gone.
  - CLI help line budget test 66 -> 68 for the `/language` command.
  - CSS radius literals kept unchanged so the Atelier glyph contract stays
    intact.

## 10. Honest limitations

- T10: the session-to-worktree pointer is process memory only (see T10).
- T09: the GUI `@` menu offers local sessions only; GUI `@file` expansion is
  not implemented (the TUI already expands `@file`).
- T08: in the GUI, assistant markdown and tool result cards are not masked;
  user bubbles, system lines, MCP URLs and errors, and credential settings are.
- Windows binaries are verified by PE header and compile; no Windows machine
  was available for a real run.
- Full wasm32 builds remain blocked by the workspace dependency tree; only the
  portable sandbox seam compiles standalone.
- The update manifest (`latest.json`) publishes the macOS app-bundle update
  unit for the auto-updater; Linux and Windows CLI packages are separate manual
  packages.
