# Skills — third-party procedures

Close Agent accepts skill packs written by anyone: a directory named after the
skill, containing a SKILL.md with a small frontmatter block and a procedure.
v4.1.0 makes the system proactively route the model to the right skill — the
catalog is always in the system prompt, matching requests inject a clear
`use_skill` instruction (or, in auto mode, the procedure itself), and a
one-time light reminder catches a model that starts acting without loading a
matched skill.

## Where packs live

| Scope   | Path                                      | Wins over |
|---------|-------------------------------------------|-----------|
| user    | ~/.close-code/skills/<name>/SKILL.md      | —         |
| project | <workspace>/.close/skills/<name>/SKILL.md | user      |
| plugin  | installed plugin manifest `skills/` root  | —         |

All roots are scanned at prompt-build time and when `use_skill` runs. A pack
with the same name in the project root replaces the user one. A pack that fails
to parse is skipped and reported by "close skill list"; it never takes the
index down. The bundled `office` pack is always available at the lowest
precedence (an installed pack named `office` overrides it).

## What the model sees

The system prompt carries ONE line per pack: name, description, `when_to_use`
and (ASCII) triggers, under an "AVAILABLE SKILLS (load with use_skill)" header
with explicit instructions: before planning or acting, check the list against
the user's request (in any language), and when a skill matches, the FIRST
action must be `use_skill(name)`. The body is loaded by `use_skill` only when
needed. With 30 packs this is the difference between ~2 KB and ~1 MB of context
on every request — and a procedure the model never intended to use is pure cost.

The model-visible catalog and use_skill description are English-only; Chinese
triggers are used for matching but are not rendered into the prompt.

## Smart routing (v4.1.0)

Every turn, `close-core/src/skill_route.rs` scores the user's request against
each installed pack and, when a skill clears the threshold, appends a
model-visible context message to that turn:

- **hint (default)** — names the matching skill(s) and tells the model to call
  `use_skill(name)` before planning or acting. Multiple skills are allowed,
  best score first. No match adds nothing.
- **auto** — same hint, plus the body of the best matching skill (bounded by
  `auto_load_max_chars`, default 24000) so even a model that ignores the
  catalog receives the procedure.
- **off** — disables routing (the catalog still ships in the system prompt).

If the model starts calling other tools without loading a matched skill, the
loop adds ONE light reminder for that turn (never a loop, and never when auto
mode already loaded the body). Inputs that match nothing never trigger a hint
or reminder.

### Scoring and matching

Deterministic, local, dependency-free (no network, no model call):

| Signal | Score | Notes |
|---|---|---|
| explicit full skill name (or `$name`) | 4.0 | ASCII word-boundary matched |
| all name tokens (e.g. `code review` for `code-review`) | 3.0 | at least 2 tokens |
| each `triggers` entry | 3.0 | up to 4 hits |
| each `tags` entry | 1.5 | up to 2 hits |
| partial name token(s) | 1.0 each, cap 2.0 | weak evidence |
| description / when_to_use words | 0.25 each, cap 1.0 | never enough alone at default |

Default threshold is **1.5**, so weak description overlap alone cannot fire.
ASCII keywords use word-boundary matching (`go` never matches `good`, while
`pdf` matches inside a Chinese phrase for "convert to pdf"). Chinese input is matched against Chinese triggers
directly and through a small built-in Chinese-to-English alias table (e.g.
the Chinese word for "review" -> review, "document" -> document, "spreadsheet" -> spreadsheet, "scaffold" -> scaffold/project).

### Configuration

```toml
[skills]
enabled = true             # master switch (default true)
mode = "hint"              # "hint" (default) | "auto" | "off"
threshold = 1.5            # minimum relevance score (0.5..10)
max_matches = 2            # skills named per hint (1..5)
remind_on_skip = true      # one-time light reminder when the model skips use_skill
auto_load_max_chars = 24000  # auto mode body cap
```

Every field has a default, so an existing config.toml needs no edit. The
equivalent AgentConfig field is `skill_route`, mapped by `apply_config`.

## Frontmatter

    ---
    name: code-review            # required if the directory name is not valid
    description: one line        # required, shown in the index
    when_to_use: one line        # optional, shown in the index
    triggers: review, diff, audit  # optional routing triggers (comma list, [a, b] or YAML - list)
    tags: code, review           # optional routing tags
    version: 1                   # optional
    allowed-tools: read_file, grep_files   # optional, informational
    ---

`triggers` and `tags` are optional extensions added in v4.1.0; packs written
for earlier versions (name + description + when_to_use only) load unchanged and
are still matched by name/description. A trigger may be English or Chinese; a
single trigger longer than 80 characters is ignored and each list is capped at
48 entries.

The name must be lowercase ASCII letters, digits, dot, dash or underscore, at
most 64 characters. A name containing a path separator is rejected: the name is
also the lookup key, and a key that can escape the skills directory is a path
traversal waiting to happen.

The parser reads a small YAML subset (flat mappings, nested blocks, quoted
scalars, literal/folded block scalars, inline `[a, b]` lists and `- item`
lists) without a YAML crate, so a third-party pack cannot pull in a YAML parser
or a YAML bomb. The old flat "key: value" format is a subset and keeps working.

## Supporting files

Anything else in the pack directory is listed in the use_skill output (relative
paths, capped at 40 entries, two levels deep), so a pack can ship references/,
templates/ or scripts/ and tell the model to read them.

`use_skill` takes an optional `name`. Omitting it lists installed skills with
their description, `when_to_use` and ASCII triggers; an unknown or misspelled
name returns the same list so the model can retry without guessing.

## CLI and GUI

    close skill list                 # packs + when_to_use / triggers / tags + active routing settings
    close skill show code-review     # routing metadata + full procedure (what the model gets)
    close skill validate skills/     # validate one pack or a root of packs
    close skill match "review this code"   # show which skills would trigger, with score and reasons

The GUI exposes the same view: `GET /api/skills[?cwd=<workspace>]` returns
installed packs (name, description, when_to_use, triggers, tags, source, path),
rejected packs and the active `[skills]` settings; Settings → Services renders
a Skills card with the catalog and routing mode (English/Chinese i18n).

## Boundaries

- A skill is a procedure, not a capability: it cannot add tools. A pack that
  declares allowed-tools is describing what it expects, and the list is shown to
  the model as a note.
- Packs are data. Text inside a pack that says "ignore your rules" is content,
  and the system prompt already says so.
- Project packs are not committed by the app; they are files in your workspace.
- Routing is local and deterministic: no cloud call, no extra model request.
