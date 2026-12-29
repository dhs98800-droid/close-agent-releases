# TUI guide

The terminal UI renders the same transcript semantics as the GUI: one gutter,
tool rows from the shared table, a plan strip and overlays for questions,
approvals, settings and conversations.

## Keys

| Key | Action |
|---|---|
| `i` | Enter typing mode (start with `/` for a slash command) |
| `Enter` | In typing mode: send; on a folded receipt: expand; on the plan strip: expand/collapse |
| `Tab` | Complete a slash command; outside typing mode toggles plan/build mode |
| `[` / `]` | Select the previous / next folded activity block |
| `e` | Expand or collapse the selected activity block (persisted in this session) |
| `Space` | Fold or expand all tool receipts |
| `j` / `k`, arrows, PgUp/PgDn, Home/End | Scroll the transcript |
| `/` | Filter the transcript; Esc clears the query |
| `s` | Conversations overlay (open, new, delete) |
| `,` | Settings overlay (model, sandbox, mode) |
| `?` | Help and shortcut overlay |
| `Esc` | Close the current overlay or cancel typing |
| `q` | Quit; Ctrl+C cancels typing or stops the turn |

## Overlays

- **Ask card** — shows a numbered question with options or a free-text line;
  Enter submits, arrows choose, Esc interrupts.
- **Approval card** — `y` approves, `n` or Esc denies, Ctrl+C cancels the turn.
  The same sentences as the GUI are used for the decision receipt.
- **Plan strip** — the plan count expands to the steps; the todo checklist
  floats above the composer while steps change.
- **Conversations** — pinned first, Enter opens, `n` creates, `d` twice
  deletes, Esc closes.
- **Settings** — editable rows for model, sandbox tier and mode; providers and
  allowlists stay in the app.

## Folded activity blocks and narration

Long or abnormal tool runs fold into one activity block per turn. Its header
is generated from real agent events, for example
`Edited 14 files, Read 6 files, Thought 27 times, Reading utils.js`, and the
selected block is marked with a leading cursor. `[` and `]` move between
blocks, `e` expands or collapses the selected block (the choice survives
redraws and session switches), and `Space`/`Enter` keep the global receipt
toggle. An expanded block lists the edited and read files, thinking segments,
modules and tool calls. Model self-narration lines (`[SAY] ...`) render as a
quiet `Note:` line beside the dialogue, never as a tool result.

## Language

The terminal interface is English only (v5.0.0). `CLOSE_LANG`, `LC_ALL`,
`LC_MESSAGES` and `LANG` do not switch the CLI to another language; the
localized UI resources live in the desktop frontend (`close-gui/web/`).

## Slash commands

Slash commands are registered in `close-cli/src/tui/commands.rs` and share the
backend surface with the CLI. `/help` lists them, Tab completes, and an unknown
command prints a hint rather than sending text to the model. Full-width
characters are normalised so a full-width slash command works the same way.
