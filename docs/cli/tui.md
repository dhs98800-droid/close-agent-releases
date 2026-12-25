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
| `Space` | Fold or expand a run of tool receipts |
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

## Localization

The TUI follows `CLOSE_LANG`, then `LC_ALL`, `LC_MESSAGES` and `LANG`.
Supported locales are en, zh, ja, ko, de, fr, es, pt and ru. The chrome is
localized from `close-cli/src/i18n.rs`; tool rows read the shared table (`zh`
for Chinese, `en` for the other locales). The default language of directly
constructed `App` instances is zh so existing frame tests stay stable.

## Slash commands

Slash commands are registered in `close-cli/src/tui/commands.rs` and share the
backend surface with the CLI. `/help` lists them, Tab completes, and an unknown
command prints a hint rather than sending text to the model. Full-width
characters are normalised so a full-width slash command works the same way.
