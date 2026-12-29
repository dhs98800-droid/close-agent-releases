# CLI documentation

The `close` binary is both a scriptable command-line client and the launcher
for the interactive terminal UI. This directory documents the command surface,
the TUI, and the output contracts.

## Entry points

- `close <command>` runs one command and exits. Commands never open the TUI
  unless the command is `app`.
- A bare `close` on a terminal opens the TUI. A bare `close` without a TTY
  prints a refusal on stderr and exits 2.
- `close --help` lists every command; `close <command> --help` shows the
  options for one command.

## Shared behaviour

- `--no-color` (or `NO_COLOR=1` / `CLOSE_NO_COLOR=1`) disables ANSI colour.
- Data paths follow `CLOSE_CODE_HOME` and `CLOSE_CODE_DATA_DIR`; tests and
  scripts should always set both.
- CLI output is English only (v5.0.0). `CLOSE_LANG` and the locale variables do
  not switch the terminal to another language; the desktop GUI keeps its own
  multi-language switcher under `close-gui/web/i18n-*.js`.
- Every command that prints JSON has a `--json` flag where documented; JSON
  output is stable for scripting.

## Documents

- `docs/cli/reference.md` — command groups, purposes and scriptable outputs.
- `docs/cli/tui.md` — TUI keys, folded activity blocks, narration notes and slash commands.
