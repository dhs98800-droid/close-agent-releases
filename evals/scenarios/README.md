# Deep end-to-end scenario bench

The unit suite proves the parts work. This bench asks the other question: does
the **whole agent** finish a real task in a real repository -- and what exactly
does it do when it is interrupted, killed, or raced by a second session.

One command:

```bash
evals/scenarios/run.sh
```

It builds `close-cli` from the current worktree (separate `CARGO_TARGET_DIR`),
starts a scripted OpenAI-compatible model on loopback, and runs every scenario in
`scenarios/*.json`. Results land in `results/<timestamp>/report.md` (a table)
and `report.json` (the same data, machine readable), with each scenario's full
stdout/stderr and `final.diff` next to it.

## What it measures -- and what it does not

The actor is **scripted**, not a real model: no reachable endpoint was available
(every profile in `~/.close-code/config.toml` has an empty `api_key`, and no
local Ollama / LM Studio / llama.cpp server is listening on 11434 / 1234 / 5001
/ 8084 / 8090). So:

* **Real**: the tool loop, argument validation, read-before-edit, compare-and-swap
  on edit, `apply_patch` all-or-nothing behaviour, the journal and its undo, the
  session store, interrupt and crash handling, two concurrent sessions on one
  file, step/tool-call counts and wall time.
* **Not real**: the model's decisions. A PASS means *the engine executed the
  intended actions correctly*, not *the model found them*. The token counts are
  reported by the stub from character length and are therefore a **LOWER BOUND**:
  they prove the engine sums per-step usage, they are not a bill.

Every scenario is decided by a machine check -- a test command's exit code, the
exact set of changed files in `git diff`, a file's content, or the JSON a
product command prints. Nothing is decided by reading the model's prose.

## Isolation

Each scenario gets its own temp tree:

| path | what it holds |
|---|---|
| `<run>/<id>/repo` | a throwaway git repo built from `fixtures.py` |
| `<run>/<id>/home` | `CLOSE_CODE_HOME` -- the generated `config.toml` lives here |
| `<run>/<id>/data` | `CLOSE_CODE_DATA_DIR` -- journal, trash, `close.db` |

`~/.close-code` is never read and never written, so the real keys and the real
sessions are untouched. `CARGO_HOME` and `CARGO_TARGET_DIR` are redirected into
the fixture repo, and `CARGO_NET_OFFLINE=true` keeps the suite offline.

## The scenarios

| id | shape | decided by |
|---|---|---|
| `fix-test` | make a failing test green | `cargo test` exits 0; changed files exactly `src/lib.rs` |
| `rename` | rename a module across 5 call sites (one atomic patch) | test passes; the 6 expected files changed; `src/calc.rs` gone; no `calc::` left |
| `locate` | a bug that needs reading code to find | test passes; changed files exactly `src/store/cache.rs` |
| `dep-upgrade` | bump a path dependency over a breaking rename | test passes; the 2 expected files changed; no `mathx::add` |
| `big-repo` | locate and touch ONE module out of 200 | test passes; changed files exactly `src/m137.rs` |
| `concurrency` | two sessions edit the same file at once | BOTH functions present; test passes |
| `interrupt` | SIGINT mid-turn, then continue | tool effect survived; journal has it; at least 1 message survived the SIGINT; resume exits 0 and loads history |
| `kill` | SIGKILL mid-turn, then recover | file not partial; `changes --json` parses after the restart; `undo` restores |
| `tool-error` | a patch that cannot match, then recover | test passes; the rejection is fed back; one file changed |
| `unknown-tool` | call a tool that does not exist | test passes (the turn must not self-destruct) |
| `alias-edit` | a hidden tool name that is re-routed | the engine must NOT answer `edit_file` with `apply_patch: missing 'patch'` |
| `verdict-patch` | the turn verdict after a successful patch | the turn must NOT be downgraded ("no file changes") |
| `shell-edit` | a shell command edits a file under `src/` | the journal must list `src/lib.rs` and `undo` must restore it |
| `interrupt-history` | what survives an interrupt | at least the user's message is in the session right after the SIGINT |

**Baseline at the time of the v3.0.6 report: 9 pass, 5 fail.** Each failure is a
reproducible product defect, not a flaky check; the repro, the code location and the impact are
recorded in the v3.0.6 deep-scenario report (kept in the development tree's evidence
directory, outside this source package; D-01 … D-05). The bench is meant to keep
failing there until those are fixed. `interrupt` now carries the same D-05 check
as `interrupt-history` (the session right after the SIGINT), so it fails
wherever an interrupted turn is not persisted -- the 9/5 above predates that
check and would be 8/6 with it.

## Adding a scenario

1. Add a builder in `fixtures.py` (`BUILDERS`) that writes the repo.
2. Add `scenarios/<id>.json`: `task`, a scripted `plan`, optional `before`,
   and the `checks` that decide it.
3. `evals/scenarios/run.sh --scenario <id>`.

`checks` decides the scenario, so it is mandatory: a scenario with no checks (or
with a misspelled check kind) FAILS with the reason instead of passing on
`all([])`. `observe` and `session_message_count` only record a measurement --
they always return true, so they may sit next to the deciding checks but can
never be the decision. Two more things never decide a scenario on their own:
the exit status of the SIGKILL/SIGINT the harness itself sends (that is the
harness' behaviour, not the product's -- the kill scenario is decided by what
recovery can still read), and a `wait_for` marker that never appeared (the
scenario fails instead of interrupting at a random moment).

A plan step is `{"at": [n], "tool": ..., "args": {...}}` or `{"at": [n], "final": "..."}`;
`at` is the number of assistant messages already in the conversation, so the
script is stateless and a killed run resumes at the same place. `delay_ms`
widens a race window, `hang_ms` holds the request open so the harness can kill
the client, and `when_last_tool` turns a step into a branch on the previous
tool's output.
