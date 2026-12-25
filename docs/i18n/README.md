# Bilingual documentation

Close Agent maintains its architecture, subsystem, CLI, security and
contribution documents in English and Simplified Chinese. This page defines the
pairing contract and the check that enforces it.

## The pairing contract

- Every in-scope document is a three-file pair in the same directory:
  `foo.md`, `foo.zh.md` and `foo.i18n.yaml`.
- The scope is declared in `docs/i18n/scope.txt`; paths outside the scope
  (release evidence, historical notes) are not part of the gate.
- Both languages carry equal authority. A pair merges whole: never land one
  language without its counterpart and refreshed record.
- Code fences and link targets must be identical in both files. Heading level
  sequences must match, so a section in one language has exactly one counterpart.

## The consistency record

`foo.i18n.yaml` holds one entry per heading section that contains prose on
either side. The key is the English heading path (`/architecture/layers`; the
root section is `/`; a repeated path gets `~2`). Each entry stores a 16-hex
hash of the English and Chinese blocks of that section, excluding fenced code
blocks (which must already be identical).

```yaml
/architecture:
  en: 0123456789abcdef
  zh: fedcba9876543210
```

Editing one language changes only that section's hash line, so a Git merge can
compose changes to different sections. A conflict means both branches changed
the same section: reconcile the prose and re-record.

## Checking and refreshing

```bash
# check structure, pairing and hashes
python3 scripts/i18n-docs-check.py .

# refresh the consistency records after editing either side
python3 scripts/i18n-docs-check.py . --write
```

The checker exits non-zero when a counterpart or record is missing, a heading
sequence or code fence differs, a link target differs, or a recorded hash is
stale. It also rejects orphan `.zh.md` files under `docs/` and `benchmarks/`.

## Authored pairs

- `CONTRIBUTING.md` — contribution workflow and rules.
- `docs/architecture-overview.md` — layers, request flow, storage and front ends.
- `docs/subsystems/*.md` — one document per subsystem.
- `docs/cli/*.md` — CLI reference, TUI keys and output contracts.
- `docs/security.md` — trust boundaries, approval, sandbox and reporting.
- `docs/testing.md`, `docs/development.md`, `docs/glossary.md`.
