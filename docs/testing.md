# Testing and gates

Close Agent treats tests and static gates as the executable contract. This page
lists how to run them, how they are isolated, and which gate protects what.

## Running the suite

```bash
export CLOSE_CODE_DATA_DIR=/tmp/close-iso/data
export CLOSE_CODE_HOME=/tmp/close-iso/home
mkdir -p "$CLOSE_CODE_DATA_DIR" "$CLOSE_CODE_HOME"

cargo test --workspace -- --test-threads=1
```

Always isolate the data directory: tests write `config.toml`, `close.db` and
journals, and must never touch `~/.close-code`. Run with
`--test-threads=1` when a suite shares process-level environment or filesystem
state; CI does the same.

## Static gates

| Gate | Command | Protects |
|---|---|---|
| Platform audit | `python3 scripts/platform-audit.py .` | Every platform-only API is behind `#[cfg]` |
| Doc claims | `python3 scripts/doc-claims.py .` | Sandbox default, bundled payloads and version claims match code |
| Tree map | `python3 scripts/map-check.py .` | `AGENT_ATLAS.md` matches crates, tools and paths |
| Workflow audit | `python3 scripts/workflow-audit.py .` | Workflows parse, are documented, and reference existing paths |
| Local-only audit | `python3 scripts/local-only-audit.py .` | No accounts, remote sync, provider-exclusive remote channels, or remote extension-store references on user-facing surfaces |
| English-only check | `python3 scripts/english-only-check.py .` | No self-authored file carries text from a non-Latin writing system, no bilingual document layout (`*.zh.md`, `*.i18n.yaml`) comes back, and the locale manifest declares one locale (the bilingual-docs gate was retired in v5.3.1) |
| Pin rule | `python3 scripts/check-pin.py --self-test` | The pin gate refuses unpinned resources and accepts pinned ones |
| Runtime locks | `python3 scripts/generate-runtime-lock.py --verify` | Locks match the manifest |
| Source package | `bash scripts/package-source.sh /tmp/pkg` then `python3 scripts/verify-source-package.py /tmp/pkg/Close-Agent-Source-*.zip` | Neutral ZIP layout and no leaked binaries/secrets |

Gate scripts have their own unit tests under `scripts/tests/`; each proves the
gate refuses a bad fixture as well as accepting a good one.

## Frontend and i18n tests

- `close-gui/tests/v300_frontend_split.rs`: each of the five client slices is
  at most 4000 lines, loads in order and is served without a token.
- `close-gui/tests/v105_static_assets.rs`: every `.js`/`.css` referenced by
  `index.html` is an embedded asset returning HTTP 200 with the right type.
- `close-gui/tests/v320_i18n_locales.rs`: nine locales, core-slice coverage
  budgets, placeholder parity, CJK guard, and runtime language normalisation
  executed in boa.
- `close-gui/tests/v313_copy_i18n.rs`: no hardcoded CJK outside locale files
  and guarded fallbacks; every referenced key exists in en and zh.
- `close-cli/tests/v320_cli_i18n.rs`: the real binary refuses bare `close`
  in nine languages, and receipt/tool-row helpers are localized.

## Terminal UI tests

`close-gui/tests/v306_web_node_suites.rs` runs the shipped JS test suites in
process with `boa_engine` (no Node required). `close-cli/tests/tui_scenarios.rs`
renders real TUI frames into a test backend; its default `App` language is zh,
so existing Chinese snapshots remain byte-identical while `run_tui` follows
`CLOSE_LANG` / `LC_ALL` / `LANG`.

## Regression discipline

- Never delete a test or add `#[ignore]` to make a change green.
- A regression test must be shown red against the old tree (for example from a
  `git archive` baseline in a separate `CARGO_TARGET_DIR`) and green after.
- Measured numbers require a script and an unfiltered log under
  `docs/evidence/`.
