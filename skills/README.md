# skills/ — third-party skill packs

Each subdirectory is one skill: a SKILL.md with a small frontmatter block and a
procedure body. Drop a pack here (or into "~/.close-code/skills/") and the agent
sees its one-line summary in the system prompt; it loads the body only when it
calls use_skill(name).

    ---
    name: code-review          # lowercase, digits, dot, dash, underscore
    description: one line      # shown in the index
    when_to_use: one line      # optional, shown in the index
    triggers: review, diff     # optional routing triggers (English or Chinese)
    tags: code, review         # optional routing tags
    version: 1                 # optional
    allowed-tools: read_file, grep_files
    ---

    # Procedure
    ...

Precedence: a project pack at "<workspace>/.close/skills/<name>/SKILL.md" wins
over a user pack with the same name. An invalid pack is listed as rejected by
"close skill list" and skipped by the index — one bad pack never breaks the rest.

The system prompt always lists every installed pack under "AVAILABLE SKILLS";
v4.1.0 also routes each turn automatically: a matching request gets a
`use_skill` hint (default `[skills] mode = "hint"`) or the loaded body
(`mode = "auto"`), and `triggers`/`tags` (comma list, `[a, b]` or YAML
list) let Chinese or English keywords match. See `docs/SKILLS.md`.

Validate before shipping:

    close skill validate skills/
    close skill show code-review
    close skill match "review this diff"
