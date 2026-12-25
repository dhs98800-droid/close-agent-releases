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
- Messages are English by default and follow `CLOSE_LANG`, `LC_ALL` and
  `LANG` for the supported locales (en, zh, ja, ko, de, fr, es, pt, ru).
- Every command that prints JSON has a `--json` flag where documented; JSON
  output is stable for scripting.

## Documents

- `docs/cli/reference.md` — command groups, purposes and scriptable outputs.
- `docs/cli/tui.md` — TUI keys, overlays, slash commands and localization.
