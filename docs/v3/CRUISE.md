# Cruise Mode (v5.3.1)

Cruise Mode is a runtime-level auto-continuation switch. While the mode is on,
a conversation keeps working across rounds **only when a round ended without a
final reply**. When the model finishes its turn, hands control back to the
user, reports a block, or the user stops it, the chain stops and says why.

It is not a prompt instruction and not a provider branch. Nothing is added to
the system prompt, the tool list or the wire contract for a model, so every
provider and every model behaves the same way. The continuation input is the
neutral user message `Continue`, written to the transcript as an ordinary user
row.

## Turning it on and off

| Front end | Action | Command / gesture |
|---|---|---|
| CLI / TUI (terminal) | Turn the mode on/off | `/cruise on`, `/cruise off`, `/cruise` (toggle) |
| CLI / TUI (terminal) | Pause / resume the chain | `/cruise pause`, `/cruise resume` |
| CLI / TUI (terminal) | Inspect state, counters and limits | `/cruise status` |
| CLI / TUI (terminal) | Stop the round in flight (pauses the chain) | Esc, Ctrl+C, `/stop`, typing `stop` |
| Desktop GUI | the Cruise button beside Send (off -> on; armed/paused -> off) | Stop button or the Cruise button while cruising, Resume in the status line |

The mode belongs to the conversation. It is stored on the session row
(`sessions.cruise`), so reopening a conversation or restarting the app
restores the mode it was left in. A new conversation starts with Cruise off.
When the mode is switched on before the first message, the new conversation
inherits it.

The chain state is separate from the mode switch:

- `idle` - no active chain (mode off, or the last chain completed);
- `running` - a chain is active and may start another automatic round;
- `paused` - the chain stopped and waits for the user or `/cruise resume`.

The paused state, stop reason, counters (rounds, stalls, tokens, elapsed time)
and the last explanation are persisted per conversation in the shared SQLite
`cruise_chains` table, so reopening a conversation shows the paused chain and
its reason in either the terminal or the desktop app. A chain that was left
`running` when the process ended is recovered as paused with reason
`interrupted`, never auto-continued after a crash or restart.

## Who decides to stop

After a turn settles, the terminal worker classifies the round
(`close_core::cruise::classify_ending`) and asks
`close_core::cruise::decide_round`:

| Round ending | How it is detected | Result | Mode |
|---|---|---|---|
| Model completed | `Done` terminal (explicit completion marker or backed final answer) | Stop: `completed` | stays on |
| Waiting for user | `NeedsInput` and the model gave a visible reply | Pause: `awaiting_user` | stays on |
| Model blocked | `Blocked` terminal, or a pre-step block | Pause: `blocked` | stays on |
| User stop | cancelled turn / Esc / Ctrl+C / `/stop` / `/cruise pause` | Pause: `cancelled` | stays on |
| Failure | `Failed` terminal (provider, tool, window, write, ...) | Pause: `failed` | stays on |
| Per-turn wall clock | `Failed` with stage `timeout` | progress: continue in a new round; no progress: Pause `time_limit` | stays on |
| Unanswered | `NeedsInput` with no visible reply, a capped round, or a truncated reply | Continue one round (subject to guardrails) | stays on |

A leftover checklist item (an open `todo_write` entry or an unresolved
mission contract) never forces a continuation on its own. It is reported in
the note of a completed chain ("checklist items remain open") so the user
knows why work may remain, while the model's own decision to stop is
respected.

Only `/cruise off` (or the GUI switch off) disables the mode. Every other
stop pauses the chain; `/cruise resume` starts a fresh chain (fresh guard
counters) and opens a round with the neutral `Continue` prompt. A real user
message also starts a fresh chain and resets the guard. A user message queued
while a round runs takes priority over a synthetic continuation and becomes the
next round's input.

## Guardrails against a loop

Guardrails protect against a runaway loop; they are not a time limit and they
never interrupt a round in progress. They are checked only at a round boundary,
and only for rounds being relayed (unanswered or timed-out with progress).

Defaults and configuration (in `[tools]` of `config.toml`; `0` disables a
guardrail):

| Setting | Default | Meaning |
|---|---|---|
| `cruise_max_rounds` | 200 | automatic continuation rounds per chain |
| `cruise_max_stalls` | 3 | consecutive relay rounds without observable progress (a real file change, a command with output or a changed exit code, or a tool result not seen earlier in the round; repeated identical failures are not progress) |
| `cruise_token_budget` | 5,000,000 | prompt + completion tokens per chain |

Progress comes from the turn itself (`AgentOutcome.progress`): a mutating call
that really changed files, a command that produced output or a changed exit
code, or a tool result not seen earlier in the turn. Repeated identical failing
tool calls do not count. A round closed by a convergence guard or a cap is
conservative: only a real file change or a non-skipped command counts.

Tokens and elapsed time are accounted for every ending, including stops.
Each guardrail pauses the chain with an English sentence that names the
numbers, for example:

- `Cruise paused: no progress for 3 consecutive rounds.`
- `Cruise paused: token budget reached (5000100 / 5000000 tokens).`
- `Cruise paused: round limit reached (200 automatic rounds). Raise
  cruise_max_rounds or use /cruise resume for a fresh chain.`

There is no wall-clock cap on a chain and no 24-hour ceiling. The per-turn
`max_turn_secs` deadline is a round boundary, not a chain killer: a round that
hits it after doing observable work continues in a fresh round; a round that
hits it without doing anything pauses with `time_limit`. Setting
`max_turn_secs = 0` disables the per-turn deadline entirely. Every Cruise
continuation round is a new turn with its own fresh per-turn deadline.

## Visibility

- The terminal status bar shows `cruise` while the mode is on and
  `cruise paused` while a paused chain waits; the status line above the
  composer and the transcript carry the exact transition sentence (why the
  chain continued or why it paused/stopped).
- `/cruise status` prints the switch, chain state and stop reason, round
  counter against the configured limit, tokens against the budget, elapsed
  seconds and the limits in force.
- The worker sends `CruiseContinued`, `CruisePaused`, `CruiseCompleted`
  and `CruiseOff` events; each carries the reason sentence, stop reason wire
  spelling, round and counters.

## Surfaces

Core:

- `close-core/src/cruise.rs` - the model-stop-aware state machine
  (`decide_round`, `RoundEnding`, `classify_ending`), the guardrails
  (`CruiseLimits`), the persisted chain record (`CruiseChainRecord`), and
  the todo/mission pending-work readers. `CruiseRoundFacts` carries an
  explicit `progress: bool` from the turn (`AgentOutcome.progress`);
  `tool_calls` / `files_changed` / `commands_run` are informational only.
  The legacy terminal-only `decide` wrapper is deprecated and retained only
  until every front end calls `decide_round`; its `CruiseStopReason::note()`
  carries generic sentences (no numbers), so display layers must show
  `result.note` from `decide_round`, which names the configured figures.

Core API contract for front ends (v5.3.1 refit):

- `AgentOutcome.progress: bool` - set by the turn loop: a mutating call really
  changed files, a command produced a new result or a changed exit code, or a
  tool returned a result not seen earlier in the turn; repeated identical
  failures are not progress.
- `CruiseRoundFacts { ending, pending_work, tool_calls, files_changed,
  commands_run, tokens, duration_ms, progress }` - `progress` is the explicit
  signal `decide_round` reads (`showed_progress()`); the counts are
  informational. A convergence guard or cap round should pass
  `files_changed > 0 || commands_run > 0` conservatively.
- `decide_round(&mut CruiseGuard, &CruiseLimits, &CruiseRoundFacts) ->
  CruiseRoundResult { decision, state, stop_reason, note }` - the only
  decision entry point for new front ends; display `result.note` (it carries
  the configured numbers).
- `classify_ending(&Terminal, cancelled, answer, ended_by) -> RoundEnding` -
  shared classification for every front end.
- The legacy `decide(&mut CruiseGuard, &Terminal, &CruiseFacts)` is deprecated
  and kept only until every front end has migrated; `CruiseStopReason::note()`
  is generic (no numbers) for that legacy path.

Config:

- `close-core/src/config/mod.rs` - `[tools] cruise_max_rounds`,
  `cruise_max_stalls`, `cruise_token_budget` with the defaults above;
  `ToolConfig::cruise_limits()` builds the `CruiseLimits` a front end uses.

HTTP / events (desktop runtime, reconciled with the GUI branch):

- `GET /api/sessions/{id}/cruise` ->
  `{ok, session_id, enabled, state, round, last_round, stalls, tokens_used, elapsed_secs, last_outcome, limits}`
  where `state` is `off|on|cruising|paused` and `last_outcome` is
  `{code, message, round}` or `null`; `limits` is
  `{max_rounds, max_stalls, token_budget, continue_prompt}` read from the same
  `[tools] cruise_*` settings as the terminal (`max_continuations` is kept as
  a one-release alias of `max_rounds`);
- `POST /api/sessions/{id}/cruise` accepts the legacy `{"enabled": bool}` or
  `{"action": "on"|"off"|"pause"|"resume"}` (optional `mode`: `plan`/`do`
  for `resume`);
- `CruiseStateChanged { session_id, enabled, phase, reason, reason_code, round, tokens_used, elapsed_secs }`
  on every switch or pause (`phase` is `off|on|paused`);
- `CruiseContinued { session_id, task_id, round, max_rounds, tokens_used, elapsed_secs }`
  when an automatic round starts and when `resume` opens its round;
- `CruiseCompleted { session_id, round, reason, stop_reason, tokens_used, elapsed_secs }`
  when the model finishes the chain and Cruise stays on;
- `POST /api/sessions/{id}/cancel` and `POST /api/cancel` pause the live
  chain(s) they stop (`cancelled`); `POST /api/cancel` does not disturb other
  conversations' armed modes.

Stop / pause codes (`reason_code` / `last_outcome.code` / `stop_reason`):

| Code | Source | Meaning |
|---|---|---|
| `completed` | core wire | model finished; chain idle, mode stays on |
| `awaiting_user` | core wire | model ended its turn and waits for the user |
| `blocked` | core wire | model reported it is blocked |
| `cancelled` | core wire | user stop gesture / pause |
| `failed` | core wire | the round failed |
| `max_continuations` | core wire | configured round limit reached |
| `no_progress` | core wire | consecutive rounds without observable progress |
| `token_budget` | core wire | configured token budget reached |
| `time_limit` | core wire | per-turn wall clock hit without progress |
| `interrupted` | core wire | previous process ended while the chain was running |
| `worker_unavailable` | GUI environment | the desktop runtime worker is not attached |
| `busy` | GUI environment | the conversation was still busy when a round was queued/resumed |
| `turned_off` | GUI environment | the user switched the mode off on purpose |
| `new_task` | GUI environment | quiet reset: a real user message retired the previous chain outcome |

Terminal (`close-cli`):

- `/cruise [on|off|pause|resume|status]` slash command, listed in the
  command table with its full usage;
- the status bar shows `cruise` / `cruise paused`;
- Esc, Ctrl+C, `/stop` and typing `stop` all go through the same stop path:
  they cancel the round in flight and pause the chain while the mode stays on;
- `/cruise pause` always reaches the worker (shared paused bit and a
  `Cruise(Pause)` input), even between two rounds, so no next round can start;
- a control command queued while a chain runs (Session, Model, Plan, Tools,
  Reasoning, StopJob, ...) pauses the chain at the next round boundary and is
  processed immediately by the worker instead of waiting for a long chain to
  end; only extra user messages keep their order behind it;
- `/cruise off` cancels a running round, disables the mode and clears the
  chain record; `/cruise resume` refuses with an explanation when the mode is
  off or the chain is not paused, resets the cancel token like a fresh submit
  (the previous Stop cannot cancel the resumed round) and starts a fresh guard;
- stale chain events that arrive after `/cruise off` are ignored and never
  flip the mode back on;
- chain records live in the shared SQLite `cruise_chains` table (the same
  table the desktop app reads and writes), updated on every boundary; the
  worker reads one shared switch at each round boundary and persists the
  `Continue` prompt as a user row.

## Tests

- `close-core/src/cruise.rs` unit tests - model-stop decision table,
  classification of every terminal, configurable guardrails, timeout handling,
  token/time accounting, serialization round trips;
- `close-cli/src/tui/app.rs` (`v531_cruise_tests`) - every `/cruise`
  action, the stop gesture pausing the chain, pause reached the worker and
  resume clearing the cancel token, stale event handling after off, status
  output, events, reopen recovery (paused and running-to-interrupted), status
  bar;
- `close-cli/src/tui/store.rs` (`v531_cruise_store_tests`) - chain record
  persistence round trip and clearing through the shared `cruise_chains` table;
- `close-cli/src/tui/mod.rs` (`v531_cruise_worker_tests`) - the real worker
  against a scripted OpenAI-compatible endpoint on loopback: a finished task,
  a finished task with open todos, a visible reply without a marker, silent
  rounds continuing until the guardrail pauses, a blocked model pausing then
  resuming into a new round, a control command pausing the chain and running
  immediately, and a Pause input stopping the next round;
- `close-gui/tests/v531_cruise.rs` - the REST switch and the desktop runtime
  with a scripted model: done with open todo items, unanswered relay rounds to
  the no-progress pause, a mid-chain stop pausing the chain, and an approval
  parking a round inside a chain;
- `close-gui/tests/v531_cruise_ux.rs` - four UI phases over REST, resume,
  restart recovery, model question and `[BLOCKED]` pause codes, guardrail
  pause and resume to completion, global stop isolation, configured limits and
  timeout endings;
- `close-gui/web/tests/cruise.test.js` - the shipped front-end script under the
  DOM shim: states, labels, ARIA, status line, Stop/Resume/Turn off requests,
  pending lock, stale responses, dictionary registration;
- `scripts/qa/v531_cruise_ux_probe.py` - real `close web` process with a
  scripted loopback model and (optionally) a real browser: chain to completion,
  question pause, user stop and resume, guardrail pause, restart persistence,
  and UI state/layout checks.

## Desktop GUI and Web

The desktop runtime consumes the same core state machine: it builds
`CruiseRoundFacts` from `AgentOutcome` (`classify_ending` for the ending,
`AgentOutcome.progress` for progress, conservative progress for guard/cap
rounds), calls `state.cruise_decide_round` (which wraps
`close_core::cruise::decide_round` and writes the chain row with
`result.state`, `result.stop_reason.as_wire()` and `result.note`), and
announces the result on the event stream.

The four UI phases map to the core chain as follows:

| UI phase | Mode flag | Core chain | Meaning | Button | Status line |
|---|---|---|---|---|---|
| `off` | off | no row | Not cruising | Cruise | transient notes only |
| `on` | on | `idle` | Armed and idle; the next task keeps going | Cruise on | `Task finished. Cruise stays on for the next task.` after `completed` |
| `cruising` | on | `running` | An automatic round (or a resumed round) is running/queued | Cruising (pulsing dot) | `Cruising - round N of M ({usage}). Stops when the model finishes or hands back, you stop it, or a guardrail pauses it.` + Stop |
| `paused` | on | `paused` | Chain stopped with a core or environment reason, resumable | Cruise paused | `Cruise paused: <reason>` + Resume + Turn off |

- The Cruise button toggles: `off -> on`, `armed/paused -> off`; while
  `cruising` it pauses the chain. The Send button becomes Stop while a round
  is live, and the status line also carries a one-click Stop.
- Stop gestures pause the live chain (mode stays on) with the core
  code `cancelled`; only an explicit off (button while armed/paused, Turn off,
  `action:off`) clears the mode and the chain row.
- `resume` opens a round with the neutral `Continue` prompt and a fresh
  guard: the resumed round is shown as round 1 but is not counted against the
  automatic-round quota, so the first automatic continuation after it is also
  round 1. A real user message starts a fresh chain and quietly retires the
  previous outcome line (`new_task`). `resume` requires the mode to be on
  and answers 409 `cruise_off` otherwise.
- A chain recovered as `interrupted` after a restart or a `busy` /
  `worker_unavailable` environment pause keeps its counters and can be resumed
  from either front end.
- Every Cruise string the UI renders lives in `CRUISE_STRINGS` inside
  `close-gui/web/cruise.js`; on load missing `cruise.*` keys are registered
  into `UI_STRINGS.en` without overwriting existing entries, so a dictionary
  swap can localize the feature. The status line is announced through
  `role="status" aria-live="polite"`; note buttons are real buttons with ids
  `cruise-note-stop`, `cruise-note-resume` and `cruise-note-off`.
- `cruise.js` accepts both `limits.max_rounds` and the one-release
  `max_continuations` alias, shows no ceiling when `max_rounds` is 0
  (unlimited), and never hard-codes 24. The legacy `paused_by_user` code is
  treated as `cancelled`.
