# Close CLI style spec v1 (draft)

> Status: **landed (implemented in stages, from 1.1.10; 4.0.2 completed the three-line error, exit codes 4/5, doctor and shell completion)**.
> The inventory in section 1 keeps the measured record of the 1.1.9 baseline as the source of the spec; for the current implementation and deferred items see section 13.

## 0. In one sentence

The CLI is responsible for exactly three things: **reporting facts** (stdout), **reporting progress** (stderr), **reporting the verdict** (exit code).
Everything else is decoration. Today's problem is that the decoration has 8 dialects, while the verdict has only 2 values.

## 1. Inventory of the current state (each item can be recomputed)

| Metric | Measured value | Command |
|---|---|---|
| Top-level subcommands | 14 | `awk '/^enum Command \{/,/^\}/' close-cli/src/main.rs \| grep -c` |
| `println!` output points | 85 | `grep -c 'println!' close-cli/src/main.rs` |
| Hard-coded column widths `{:<N}` | 22 places, 12 widths | `grep -o '{:<[0-9]*}' close-cli/src/main.rs \| sort \| uniq -c` |
| ANSI color on a TTY | **0 ESC sequences** | `script -q /dev/null close usage \| grep -c $'\033'` |
| Output dialects | **8** (table below) | manual classification, each with line numbers |
| Exit code values | **0 / 1** | only one `process::exit` at `main.rs:1015`; the rest rely on anyhow |

### 1.1 Eight dialects

| # | Shape | Sample | Location |
|---|---|---|---|
| 1 | ASCII box | `+---…---+` / `\|  Kernel tasks : 3  \|` | `main.rs:805-820` |
| 2 | Rule of 38 dashes | `--------------------------------------` | `main.rs:848,871` |
| 3 | `k=v` single line | `map: files=9341 symbols=108544 …` | `main.rs:1094-1103` |
| 4 | `[trace] k=v` | `[trace] usage prompt=7127 …` | `main.rs:854-869` |
| 5 | Status prefix | `ok    name  (3 tools)` / `fail  name  (…)` | `main.rs:370-372` |
| 6 | List item | `  - apply_patch: Apply a FREEFORM patch…` | `main.rs:900` |
| 7 | Uppercase header + hard-coded widths | `NAME  WIRE  MODEL  BASE URL  ACTIVE` | `main.rs:1201-1208` |
| 8 | Numbers inside a sentence | `installed plugin 'x' -> /path (signature verified; blake3 …)` | `main.rs:453` |

`usage` is the ninth: `{:<12}` + `·` separator + a `By model:` second-level heading (`main.rs:1416-1437`).
The `self-test` box width is hard-coded to 38 columns, so wider numbers misalign (`{:<26}|` at `:808`).

### 1.2 Three P0 hard faults (not an aesthetic problem)

**(a) Every argument error is swallowed into the TUI.** `main.rs:299-305` routes every `Err(_)` from `try_parse`
as a "double-click launch" to `tui::run_tui()`, whose first act is `enable_raw_mode()`
(`tui/mod.rs:39`). Measured:

```
close modles          -> exit=1  Error: Device not configured (os error 6)
close models lst      -> exit=1  Error: Device not configured (os error 6)
close --badflag       -> exit=1  Error: Device not configured (os error 6)
```

Misspell one letter and the user sees a POSIX error that has nothing to do with the typo. clap had already written
`error: unexpected argument '--badflag'`, and this one `Err(_)` line threw it away.

**(b) Progress information shares the stream with the answer.** The four `[trace] ...` lines of `--trace` go through `println!`
(`main.rs:854-869`), so the answer file of `close ask "..." --trace > answer.txt` is contaminated with
token counts. Only the tool trace goes through `eprintln!` (`main.rs:787`).

**(c) Exit codes carry no meaning.** Only 0 and 1. A script cannot tell "not configured" (go fill in the key),
"policy denied" (change the sandbox), "upstream 5xx" (retry). Measured:
`close plugin info nope` -> exit=1, `close tools` -> exit=0, and everything else the same.

### 1.3 Two more facts (relevant to this spec, but implementation defects)

- The in-app CLI binary `close --version` prints **1.1.7**, while `close-cli/Cargo.toml` and
  `CFBundleShortVersionString` are both 1.1.9 -- `close-cli` was not rebuilt when packaging.
- The TUI uses ANSI named colors (`Color::Cyan/Magenta/Green/Yellow`, 20 places in `tui/render.rs`),
  while the GUI uses a low-saturation paper palette such as `--ink #1d1d1f`, `--err #8B3A3A`. Two visual languages for one product.

## 2. Four principles

1. **One command = one fact + one verdict + one next step.** If any of the three is missing, the user has to guess.
2. **Each of the three channels carries exactly one thing.** stdout carries only data, stderr only progress, exit codes only the verdict.
   Any "human-readable progress" that goes to stdout is a bug.
3. **Human default, machine on demand, same facts.** `--format` is not a second rendering logic,
   but another layout of the same `data`.
4. **Color is semantics, not decoration.** With color removed not one piece of information is lost; color only speeds things up.

## 3. Naming and arguments

- Only two kinds at the top level: **noun groups** (`models` `plugins` `mcp` `usage` `sessions`) and
  **single actions** (`ask` `fix` `map` `eval` `export`). Verbs are not mixed with noun groups on the same level.
- Collection names are always plural: `plugin` -> `plugins`, with the old name kept as a hidden alias (`#[command(hide = true)]`).
- Arguments: kebab-case; booleans always come in `--x` / `--no-x` pairs; the default value of any value-taking option must be visible in `--help`.
- `--json` is kept as an alias for `--format json`, not removed (existing scripts use it).
- Help text: a one-line English summary <= 72 chars, details go into the `--help` body. Today the comment on `ask --wire` has
  5 lines of explanation that end up in `--help`; that is not help, that is a changelog.

## 4. Typography: only 7 primitives allowed

Every output must decompose into a combination of these 7 primitives; any shape that cannot is a new dialect and is not allowed.

| Primitive | Shape | Rule |
|---|---|---|
| `head` | `models list` with `5 profiles` on the right | lowercase command path; **one** blank line after it; no `===`, no box |
| `row` | 2 spaces between columns; text left-aligned, numbers right-aligned | column widths computed from content, never hard-coded; no padding on the last column |
| `kv` | `wire      openai` | key width = min(longest key, 14) + 2; hanging indent of 2 when wrapped |
| `status` | 2 columns at the start of the line: `✓` `✗` `!` `·` followed by 1 space | must also have text; never rely on the symbol alone |
| `note` | `  hint: close models list` | fixed 2-space indent, `dim` color |
| `bullet` | `⏺ apply_patch` | first line of a block; `accent` color symbol + bold name |
| `elbow` | `  ⎿ Apply a FREEFORM patch…` | second line of a block; 2-space indent + `dim` color |

The last two were added when this spec was implemented (`close-cli/src/style.rs`): `close tools` has 40 entries with
several hundred characters of description each; laid out with `row` they are a wall of text, while `bullet`+`elbow` makes readable blocks.
This is a **spec addition**, not an implementation violation -- which is why it is written here rather than left in a code comment.

**Forbidden**: `+---+` boxes, whole-line rules of >= 3 identical characters, hard-coded `{:<26}`, two kinds of separators in one line,
line breaks inside `row`.

**Width**: `W = min($COLUMNS, 100)`, and `W = 80` when not a TTY. On overflow truncate by priority
(the last column is truncated first), truncation mark `…`; path-like values keep their tail (`/…/plugins/x.wasm`).

Sample (`close models list`):

```
models list                                    5 profiles

  model-fast         openai     model-fast         api.example.com
  model-pro          openai     model-pro          api.example.com
  flint-40b-a2.5b    openai     flint-40b-a2.5b    127.0.0.1:8084
✓ model-local        openai     model-local        127.0.0.1:11434
```

## 5. Palette (derived from the GUI, nothing new invented)

| token | Use | Light (= current GUI value) | Dark | 8-color fallback |
|---|---|---|---|---|
| `ink` | Body | `#1d1d1f` (`--ink`) | `#e8e8ed` | default |
| `dim` | Counts/secondary | `#6e6e73` (`--muted`) | `#8e8e93` | `2` (faint) |
| `ok` | Success | `#3A6B4A` (`--ok`) | `#7FBF8F` | `32` |
| `warn` | Warning | `#8B6B4A` (`--warn`) | `#C9A46A` | `33` |
| `err` | Failure | `#8B3A3A` (`--err`) | `#D98A8A` | `31` |
| `accent` | Current item | `#4F46E5` (`--accent`) | `#A5A0FF` | `35` |

Decision order: `NO_COLOR` or `--no-color` or not a TTY -> no color; otherwise `CLOSE_THEME=light|dark`
takes priority, then the last field of `COLORFGBG` (`<8` means dark background), default light; if `COLORTERM` contains `truecolor`
use the hex values above, otherwise fall back to 8 colors. The three dark values are new and **have not been compared on a real machine**.

## 6. Exit codes

| Code | Meaning | Produced by |
|---|---|---|
| 0 | Success | normal return |
| 1 | Runtime failure (tool error, file missing, definite failure other than upstream 4xx/5xx) | anyhow |
| 2 | Usage error (unknown argument, missing required, misspelled subcommand) | clap |
| 3 | Not configured (no usable provider / missing key) | `ensure_configured` |
| 4 | Capability policy denied (sandbox / allowlist) | `main::report_cli_error`: `SANDBOX_UNAVAILABLE` / sandbox-denial errors |
| 5 | Upstream failure (connection, timeout, 5xx / provider error) | `main::report_cli_error`: provider / HTTP 5xx / 429 / connection failure |
| 130 | Interrupted by Ctrl+C | SIGINT |

Scripts only need to remember 0/2/3/4/5; 130 is left to the shell.

## 7. Error copy: fixed three lines

```
close: ✗ models: profile 'gpt' not found
       config: ~/.close-code/config.toml (5 profiles)
  hint: close models list
```

- Line 1: `close: ✗ <domain>: <fact>`, one sentence saying **what happened**; no stack trace, no OS errno.
- Line 2: **where** it happened (config file, directory, endpoint); `~` abbreviation allowed.
- Line 3: `hint:` the **next command**, which must be a single copy-pasteable command.

Compare with today (`plugin info nope`): `Error: plugin 'nope' not found in ~/.close-code/plugins`
-- no next step, and it prints the absolute home path into the log. `ensure_configured` (`main.rs:699-704`)
is the only place in the whole project with a next step, but it uses `⚠` + three numbered items, which is incompatible with the three-line form and needs to be merged.

## 8. Progress and streaming

| Case | Shape |
|---|---|
| TTY | single line on stderr overwritten in place: `⠋ asking… 3 steps · 12.4k tok`, line cleared at the end |
| Not a TTY | one line per event: `[tool] grep ok 12ms args=…` |
| `--quiet` | only the final facts |
| `--verbose` | all fields that `--trace` has today |

The event line format is fixed: `[<kind>] <name> <status> <ms>ms <key=value>…`, `kind ∈ tool|mcp|http`.

## 9. Machine mode

Global `--format text|json|jsonl|md` (`--json` = `--format json`).

`json` envelope (every command has the same shell; `data` is the command's own shape):

```json
{"v":1,"ok":true,"cmd":"models.list","data":{"profiles":[...]},"usage":null,"ms":12}
{"v":1,"ok":false,"cmd":"models.list","error":{"code":"config","message":"…","hint":"close models add …"}}
```

`jsonl` is used only for long tasks (`ask`/`fix`/`eval`), with six fixed event names:
`run.started` `step.started` `tool.called` `tool.result` `run.finished` `error`.

**Hard constraint**: `data` has exactly one source. `--format` only changes the layout; it must never happen that "a field present in JSON is missing from the text output".

## 10. Per-command migration

| Command | Current dialect | Target |
|---|---|---|
| `self-test` | box (#1) | `kv` five lines + `✓ event bus ok` |
| `ask` | rule + `Answer:` (#2) | `head` + body + `· 3 steps · 12.4k tok`; all trace goes to stderr |
| `tools` | list items (#6) | `row`: `name` + a one-line summary (truncated to one column) |
| `models list` | uppercase header (#7) | `row` + `✓` marks the current one |
| `models discover/add/use/remove` | sentence (#8) | one line `✓ <action>: <object>` |
| `usage` | second-level heading + `·` (dialect 9) | `kv` four lines + a per-model `row` table |
| `map` | `k=v` (#3) | `kv` + optional `--print` body |
| `sandbox show` | mixed `key: value` | `kv`; allowlist wraps with hanging indent |
| `mcp list` | `ok/fail` (#5) | `✓`/`✗` + tool count |
| `plugins list` | `id v1.0 1234 bytes` | `row`: id / version / size / signature status |
| `eval` / `fix` | summary sentence | `head` + `row` + verdict on the last line |
| `export` | dumps the body directly | unchanged (the body is the fact); `--format md` already exists |
| `evolve` | multi-paragraph narrative | `step.started` style: one line per step |

## 11. Acceptance (scriptable, 6 items)

```sh
# 1 usage errors must go through clap and exit=2, and must not enter the TUI
close --badflag; echo $?                      # expected 2, stderr contains "error:"
# 2 progress information must not go to stdout
close ask "x" --provider mock --trace >/tmp/a.txt 2>/tmp/b.txt
grep -c '\[trace\]' /tmp/a.txt                # expected 0
# 3 no color when not a TTY
close usage | grep -c $'\033'                 # expected 0
# 4 JSON parses and the envelope is complete
close models list --format json | jq -e '.v==1 and .ok and .cmd' >/dev/null
# 5 tables do not overflow: longest line <= W at 40/80/120 columns
for w in 40 80 120; do COLUMNS=$w close models list | awk '{print length}' | sort -rn | head -1; done
# 6 help is no more than 60 lines
close --help | wc -l
```

## 12. What this spec does not do

- Does not change any existing flag name; add only, never remove (script compatibility).
- Does not introduce a parser other than clap; does not pull in a third-party color crate (30 lines of our own beyond `anstyle` is enough).
- Does not change the TUI layout or keybindings; recoloring the TUI is a separate item.
- Does not add new commands. `sessions` / `resume` / hard budget caps are feature topics,
  see `CLI-research-2026-12-02`, and are not stuffed into the style spec.
- Does not build an i18n framework. `detect_language()` (`main.rs:515`, currently `#[allow(dead_code)]`)
  is already a ready hook: copy can be emitted in Chinese/English by `LANG`, but **structure, symbols and exit codes are not translated**.

## 13. Implementation status (landed in 1.1.10, reviewed in 4.0.2)

The code is in `close-cli/src/style.rs` (the only place that emits ANSI); `close-cli/tests/style_contract.rs`
pins the invariants below as 10 tests, and `style.rs` has 6 more unit tests (width/truncation/alignment/zero ANSI).

**Wired commands**: `--help` (wordmark + examples), the rejection of a bare `close` (wordmark + three lines),
`models list`, `providers`, `tools` (`--all` prints the full text), `usage`, `plugin list`,
`self-test`, `ensure_configured` (converted to the three-line form and `exit 3`), the `[tool]` lines of `ask --trace`
(machine format unchanged; only the status is colored on a TTY).

**Color decision** (`Style::resolve`): if any of `NO_COLOR` / `CLICOLOR=0` / `TERM=dumb` / not a TTY /
`--no-color` / `CLOSE_NO_COLOR=1` holds -> no color; `COLORTERM` containing `truecolor` uses 24-bit,
otherwise 8 colors; `CLOSE_THEME` or `COLORFGBG` decides light/dark. `--no-color` and the environment variables above are read from argv/env **before parsing**
(`style::disabled_by_env`), because help is printed by the parser itself; and clap's `ColorChoice` must be set to `Never` at the same time -- switching off only our own decoration still leaves clap coloring `Usage:` and placeholders,
and `--no-color --help` leaves 22 sequences behind.

**Measured** (real TTY, `script -q /dev/null`; the numbers are the count of **ESC characters**, not lines containing ESC):

| Case | ESC characters | Of which 24-bit color |
|---|---|---|
| TTY `models list` | 30 | 14 |
| TTY `--no-color` | 0 | 0 |
| TTY `NO_COLOR=1` | 0 | 0 |
| TTY `TERM=dumb` | 0 | 0 |
| TTY `--help` | 71 | -- |
| TTY `--no-color --help` | 0 | 0 |
| TTY `CLOSE_NO_COLOR=1 --help` | 0 | 0 |
| TTY without `COLORTERM` | 30 | 0 (falls back to 8 colors) |

Before the fix, `--no-color --help` was **53 ESC characters / 22 lines** (clap's own `Usage:` and placeholders),
which is exactly the evidence that "switching off only our own decoration is not enough".

**Width**: `table` first computes column widths from content; when too wide it shrinks from the last column backwards (down to 1 column),
then the whole line gets one final hard truncation; `note` (hint) **wraps instead of truncating** -- `close models add --name ...
--base-url ...` does not fit in 40 columns, and truncating it to `…` would produce a command that cannot run; `status` and `kv` values are truncated.
`--help` wraps through clap's `wrap_help` feature + `term_width(W)`, otherwise clap lays out at 100 columns on a pipe.
Measured (`models list` / `providers` / `tools` / `self-test` / `plugin list` / `--help`):
`COLUMNS=40` longest 40, `60` longest 60, `80` longest 80, `120` longest 100; no line overflows.

**4.0.2 review status** (completed / deferred with reasons):

- **Completed -- section 7 three-line error**: `main::report_cli_error` uniformly emits, for all top-level errors,
  `close: ✗ <fact>`, an indented detail line and `  hint:` next step, keeping the original error message (script tests can still match by substring).
- **Completed -- section 6 exit codes**: 1 = runtime failure, 2 = usage error (clap), 3 = not configured (`ensure_configured`),
  4 = capability policy denied (`SANDBOX_UNAVAILABLE` / sandbox denial), 5 = upstream failure (provider / HTTP 5xx / 429 / connection failure);
  `close app` not finding a `.app` is changed to the three-line form + exit 1, no longer borrowing 5.
- **Completed -- palette contrast**: `every_token_clears_wcag_on_the_backgrounds_people_actually_use` in `close-cli/src/style.rs`
  covers 7 backgrounds (including 3 dark ones) and asserts 4.5:1; on-device visual comparison is still a manual visual item and no longer blocks the contract.
- **Deferred -- section 8 single-line overwriting progress line / spinner**: non-TTY and `--trace` already have per-event lines; the TTY single-line overwrite for `ask` needs PTY behavior acceptance, and the current per-event lines are already locked by tests; left as a visual optimization for a later version, without introducing behavior risk.
- **Deferred -- section 9 global `--format text|json|jsonl|md`**: the existing per-command `--json` is a published script contract;
  changing it to a single envelope (`v/ok/cmd/data`) would change the output shape, which is a breaking change and needs a unified design in a major release.
- **Deferred -- section 10 rewriting the remaining commands primitive by primitive**: the current output of `fix` / `sandbox` / `map` / `evolve` / `mcp` /
  `export` / `plugin add|remove|info` all have tests and script-compatibility constraints; 4.0.2 does not change their output structure.
- **Deferred -- section 5 manual comparison of dark values**: numeric contrast is already automated; eyeballing needs manual terminal samples and does not affect functional correctness.
