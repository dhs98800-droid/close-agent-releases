# Development guide

This guide covers day-to-day development in the Close Agent repository: build
caches, the CI workflow matrix, the feature flags, and the red-probe workflow for
regressions.

## Toolchain

- Rust stable (edition 2021). The workspace version lives in `[workspace.package]`
  in the root `Cargo.toml`; never bump it inside a feature branch.
- Python 3.9+ for scripts and gates; PyYAML is needed by
  `scripts/workflow-audit.py`. The browser client is plain JS with no Node or
  npm build step.
- Build entry points: `build.sh` for macOS/Linux and `build.ps1` for Windows.

## Reusing the build cache

A full workspace build is large. Point `CARGO_TARGET_DIR` at an existing target
directory to reuse dependency artifacts, and cap parallelism when the machine is
shared:

```bash
export CARGO_TARGET_DIR=/path/to/existing/target
export CARGO_BUILD_JOBS=2
cargo test -p close-cli --test v320_cli_i18n -- --test-threads=1
```

For a baseline probe use a separate target directory so the old and new trees
never share fingerprints.

## Worktrees and branches

Large comparisons run in linked worktrees under `.worktrees/<name>`:

```bash
git worktree add -b feature/name .worktrees/name main
```

`.worktrees/`, `target/` and local scratch files are excluded from the neutral
source package by `scripts/package-source.sh`.

## CI workflows

The `.github/workflows/` directory is a matrix; each workflow has one job family:

- `ci.yml` — test matrix (Linux, macOS, Windows), Linux compile gate, static
  gates, real-WebKit UI acceptance.
- `e2e.yml` — CLI/GUI end-to-end suites on three operating systems.
- `sandbox.yml` — sandbox/approval suites on three platforms plus the optional `platform-native` PTY feature.
- `package-smoke.yml` — package the neutral source ZIP, verify it, unpack it and
  run the gates inside the unpacked tree.
- `release.yml` — release pin checks, package round trip and manifest generation.
- `cross-platform.yml` — compile checks across the declared target matrix.
- `bench.yml` — capability and performance benchmarks with saved reports.
- `i18n-docs.yml` — locale tests, bilingual docs pairing and workflow audit.

`scripts/workflow-audit.py` verifies YAML validity, pinned actions, referenced
repo paths andREADME coverage; run it after editing any workflow.

## Feature flags and neutrality

`close-core` has `default = []` and one opt-in feature, `platform-native`
(real PTY on Unix). The kernel sandbox backends (macOS Seatbelt, Linux
bwrap→Landlock, Windows ACL) are compiled per target in the default build with
runtime probes and fail-closed selection. Platform-only code must be behind
`#[cfg]` or runtime probing; `scripts/platform-audit.py` enforces this.

## Red probes

When fixing a bug or adding a gate, prove the test fails on the old tree:

```bash
git archive --format=tar <base-commit> | tar -x -C /tmp/close-baseline
cd /tmp/close-baseline
CARGO_TARGET_DIR=/tmp/close-baseline-target cargo test -p close-cli --test v320_cli_i18n -- --test-threads=1
```

Record the failing output under `docs/evidence/` next to the passing run.
