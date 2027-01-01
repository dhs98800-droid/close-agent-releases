# CI and cross-platform build workflows

> Up one level: [docs/README.md](./README.md) · [AGENT_ATLAS.md](../AGENT_ATLAS.md)

| Workflow | What it does | Blocks? |
|---|---|---|
| \`workflows/ci.yml\` | test matrix (Linux + macOS + Windows) runs \`cargo test --workspace -- --test-threads=1\`; \`linux-compiles\` runs \`cargo check --workspace --all-targets\` on Ubuntu; \`static-gates\` runs docs / atlas / pin / platform audit / workflow audit / bilingual docs / benchmark structure gates and neutrality checks | Yes (red tests or gates mean red) |
| \`workflows/e2e.yml\` | Three-platform CLI and GUI end-to-end suites (startup contract, TUI scenarios, nine-language CLI, GUI contract and workspace) | Yes |
| \`workflows/sandbox.yml\` | Sandbox/approval tests built with the default policy (three platforms) + \`platform-native\` feature tests (macOS/Linux) + platform API cfg audit | Yes |
| \`workflows/package-smoke.yml\` | Build neutral source ZIP -> acceptance -> unpack -> run all static gates and self-tests inside the unpacked tree | Yes |
| \`workflows/release.yml\` | Version consistency, pin self-test, runtime lock, manifest gate, neutral source package round trip, release manifest dry run | Yes |
| \`workflows/cross-platform.yml\` | Compile checks on the target matrix declared in \`build/targets.toml\` (Linux excludes close-app) | Yes |
| \`workflows/bench.yml\` | 13 capability and performance benchmarks (real CLI/HTTP paths, budget gates) + microkernel criterion benches compile | Yes (red on capability or budget failure) |
| \`workflows/i18n-docs.yml\` | Nine-language GUI gate, terminal copy catalogue, CLI nine-language end-to-end, bilingual docs pairing and workflow audit | Yes |
| \`workflows/build-macos.yml\` | macOS arm64 \`.app\` + \`.dmg\`, via \`build.sh\` | Yes (fails when resources are not pinned; no longer silently skipped) |
| \`workflows/build-windows.yml\` | Windows x64 NSIS installer, via \`build.ps1\` | Yes (same as above) |

## Iron rules (set after the v1.0.98 audit, completed in v3.0.6)

All three workflows must call the **same build entry point** (`build.sh` / `build.ps1`).
Historically they each ran a private pipeline, so CI was green while shipped packages missed resources.

What v3.0.6 added is the "green light" itself:

- **The pin gate has only one implementation**: `scripts/check-pin.py`. The era of three places each counting
  `"sha256": ""` is over -- those versions counted `bundled`
  close-cli / close-mcp as unpinned, so `ok` was always 0, and the following fetch / build /
  upload all got skipped by `if: ok == 1`, so tagging produced "success with zero artifacts".
- **Unpinned must be red, not green**: `build-windows.yml` / `build-macos.yml` now have a step
  "A release build must have pinned resources"; `ok != 1` does `exit 1` and says
  which entry needs pinning. The build steps themselves also carry `CLOSE_REQUIRE_PINNED=1` (`-Strict`).
- **Keep the two gates distinct**: "Manifest gate" tests resources not being filled in (a clean checkout always exits 2),
  "Pin gate" tests whether a sha256 is pinned. The old step was called "Guard fires on an unpinned tree"
  but did not pass `CLOSE_REQUIRE_PINNED`, so what it actually measured was the former.
- **`linux-compiles` only proves it compiles**: in `build/targets.toml` Linux is still
  `verified = false`; it is not a release target.

## Steps that are not gates

`cargo clippy -- -W ...` only prints warnings and never fails, so the step is named
"Clippy (advisory: warnings, never blocks)". Calling it a gate only makes people think it blocks something.
