# Terminal UI and CLI

`close-cli` provides the `close` command and a three-pane terminal TUI. Both
share the tool surface and persistence layer with the GUI.

## CLI surface

`close-cli/src/main.rs` defines the clap command table: 44 visible top-level
commands (plus 5 hidden maintenance entries: `profile`, `office`, `hooks`, `im`,
`subagents`). The visible set is `app`, `self-test`, `ask`, `tools`, `eval`,
`fix`, `sandbox`, `services`, `permission`, `trust`, `map`, `evolve`,
`providers`, `models`, `usage`, `mcp`, `plugin`, `export`, `session`, `memory`,
`settings`, `plan`, `jobs`, `undo`, `changes`, `files`, `attach`, `advisor`,
`skill`, `tasks`, `allowlist`, `update`, `item`, `close`, `schedule`, `goal`,
`team`, `workflow`, `webhook`, `serve`, `sdk`, `acp`, `web`, `auth`. Full
reference: `docs/cli/reference.md`.

A bare `close` on a terminal opens the TUI; bare `close` without a TTY prints a
three-line refusal on stderr and exits 2. `close-cli/src/app_client.rs` talks to
the running app-server protocol; `close serve` is the local TCP daemon (protocol
1.2); `close-cli/src/shared.rs` builds the shared tool surface;
`close-cli/src/tool_row.rs` renders the same rows as the GUI.

## TUI

- `tui/app.rs` is the state machine and event loop.
- `tui/render.rs` draws the transcript, plan strip, todo panel, automation panel
  and overlays.
- `tui/commands.rs` is the slash-command registry (33 commands:
  `/help`, `/new`, `/clear`, `/sessions`, `/load`, `/save`, `/rename`,
  `/delete`, `/model`, `/provider`, `/settings`, `/think`, `/effort`,
  `/plan`, `/history`, `/search`, `/compact`, `/tools`, `/changes`, `/jobs`,
  `/undo`, `/redo`, `/export`, `/workspace`, `/mcp`, `/allowlist`, `/usage`,
  `/doctor`, `/automation`, `/quit`, `/steer`, `/inject`, `/followup`);
  `g07_tui_commands.rs` checks help, completion and real backends.
- `tui/store.rs` persists conversations, `tui/undo.rs` snapshots edits,
  `tui/refs.rs` injects `@file` references.

## Localization

`close-cli/src/i18n.rs` holds nine locales (en, zh, ja, ko, de, fr, es, pt, ru)
for CLI/TUI chrome and receipt strings. Locale resolution is
`CLOSE_LANG` → `LC_ALL` → `LC_MESSAGES` → `LANG` → English; region and
encoding suffixes are stripped. `App` defaults to zh for direct construction so
existing render snapshots stay identical; `run_tui()` applies detected locale.
Every key has a real zh translation (no zh=English leftovers) and the automation
panel uses its own `auto.*` keys. Tool rows use the shared
`tool-text.json` table (`zh` for Chinese, `en` for every other locale).

## Tests

`launch_contract.rs` pins launch refusal and help; `style_contract.rs` checks
terminal width, colour and the 62-line root help budget; `tui_scenarios.rs`
renders frames; `g07_*_parity.rs` pins CLI/GUI tool surface equality;
`v320_cli_i18n.rs` runs the binary in all nine languages.
