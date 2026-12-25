# Contributing to Close Agent

Close Agent is a local-first desktop AI coding agent written in Rust: a kernel
(`close-core`), a local axum service with an embedded plain-JS web UI
(`close-gui`), a terminal UI and CLI (`close-cli`), an app-server wire
protocol (`close-app-server`), and the sandbox/plugin crates around them.
This guide is the short path from a clean checkout to a reviewable change; the
machine-checked rules and invariants live in `docs/ARCHITECTURE.md`.

## Before you start

- Read `docs/ARCHITECTURE.md` (invariants I1–I9), `AGENT_ATLAS.md` (which file owns what) and `docs/README.md` (documentation index).
  If an invariant and a task disagree, stop and report — do not weaken the invariant.
- Use a clean branch or a linked worktree. Never commit inside `~/.close-code` or
  touch a real keychain entry: every test writes to `CLOSE_CODE_DATA_DIR` and
  `CLOSE_CODE_HOME`, so point both at a temporary directory.
- The source tree must stay neutral: platform-only APIs go behind `#[cfg(...)]`
  or runtime detection, never behind a default-on platform feature.

## Build and test

```bash
# Static gates (no compiler, a few seconds)
python3 scripts/platform-audit.py .
python3 scripts/doc-claims.py .
python3 scripts/map-check.py .
python3 scripts/workflow-audit.py .
python3 scripts/i18n-docs-check.py .
python3 scripts/check-pin.py --self-test

# CLI/TUI and GUI unit + integration tests (isolated data dirs)
CLOSE_CODE_DATA_DIR=/tmp/close-iso/data CLOSE_CODE_HOME=/tmp/close-iso/home \
  cargo test -p close-cli --test v320_cli_i18n -- --test-threads=1
CLOSE_CODE_DATA_DIR=/tmp/close-iso/data CLOSE_CODE_HOME=/tmp/close-iso/home \
  cargo test -p close-gui --test v320_i18n_locales -- --test-threads=1
```

The unified build entry points are `build.sh` (macOS/Linux) and `build.ps1`
(Windows). CI calls the same entry points; do not add a private build pipeline.

## Changing code

- **Tools**: add `close-core/src/tools/<name>.rs`, register it in
  `BUILTIN_TOOL_NAMES` and decide its visibility in `MODEL_EXPOSED_TOOLS`; never
  hand-edit the generated tool list in docs. The tool manual is injected into the
  system prompt (invariant I4).
- **UI copy**: every user-visible string lives in `close-gui/web/i18n-core.js`
  (en + zh, complete) or a locale overlay `close-gui/web/i18n-<code>.js`. New
  keys must be added to en and zh together; core-slice keys must be translated
  in every locale. The terminal catalogue is `close-cli/src/i18n.rs`.
- **Browser assets**: a new script or stylesheet must be added to
  `close-gui/web/index.html` and to `EMBEDDED_ASSETS` in
  `close-gui/src/server.rs`, or the page receives a 404.
- **Protocol**: changes to `close-app-server` keep the compatibility promise in
  its `lib.rs` and update the protocol documentation and tests in the same commit.
- **Writes**: every write is journaled before it lands and deletes go to the
  trash (invariant I2). Never bypass `journal.rs` or `paths.rs`.

## Documentation

Documents under the bilingual contract are pairs: `foo.md`, `foo.zh.md` and
`foo.i18n.yaml` in the same directory. The scope is `docs/i18n/scope.txt`.
After editing either side run:

```bash
python3 scripts/i18n-docs-check.py . --write
python3 scripts/i18n-docs-check.py .
```

`--write` refreshes the per-section hashes in `.i18n.yaml`; the diff is the
reviewable act of confirming that both languages say the same thing. Code blocks
and link targets must be identical in both files.

## Contributor License Agreement (ICLA)

By submitting a pull request that contains code, a patch, documentation or other
material intended for inclusion in Close Agent (a "Contribution"), and checking
the acceptance box in the pull request template, You accept this Individual
Contributor License Agreement ("ICLA") with Cognition Assembly (the
"Maintainer"). No separate signature, form or service is required.

You keep ownership of Your Contribution. This ICLA does not assign copyright to
the Maintainer.

1. **Copyright license.** You grant the Maintainer a perpetual, worldwide,
   non-exclusive, royalty-free, irrevocable license to reproduce, prepare
   derivative works of, publicly display, publicly perform, sublicense and
   distribute Your Contribution and derivative works, under the project's
   current license (MIT OR Apache-2.0) or under any other license the Maintainer
   chooses in the future, including relicensing and republishing under different
   terms.
2. **Patent license.** You grant the Maintainer and recipients of software
   distributed by the Maintainer a perpetual, worldwide, non-exclusive,
   royalty-free, irrevocable patent license to make, have made, use, offer to
   sell, sell, import and otherwise transfer Your Contribution, limited to
   patent claims necessarily infringed by Your Contribution alone or in
   combination with the project.
3. **Your representations.** You represent that: (a) You are legally entitled to
   grant the licenses above; (b) each Contribution is Your original work, or You
   have enough rights to submit it and grant the licenses above; (c) if Your
   employer has rights in the Contribution, You have permission to submit it or
   the employer has waived those rights; and (d) You will not knowingly submit
   material that violates third-party rights.
4. **No warranty or support duty.** Contributions are provided "as is", without
   warranties of any kind, and the Maintainer is not required to use, merge or
   support any Contribution.
5. **Outbound licensing.** The Maintainer may distribute the project, including
   Your Contribution, under the current dual license or any other license terms,
   so the project can be relicensed and republished as a whole.

Nothing here requires copyright assignment, and You may keep using Your
Contribution for any purpose.

During the initial release phase the project primarily collects issue reports
and bug feedback; unsolicited code contributions may not be reviewed promptly.

## Commits and review

- One conventional commit per work item; stage files explicitly.
- Never delete or `#[ignore]` an existing test. Regression tests must fail on the
  old tree before the fix and pass after it.
- Measured numbers need a script and saved raw output under `docs/evidence/`.
- Keep each frontend slice at or below 4000 lines; move new UI into a new JS file.
- Do not edit historical `CHANGELOG-*.md` files.

## Reporting a security issue

Do not open a public issue with exploit details. Follow `docs/security.md`
(Reporting a vulnerability) and send a minimal reproduction with the affected
version, platform and configuration.
