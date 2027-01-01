# Packaging guide -- Close Agent source package

> This document is for anyone who receives the source ZIP and wants to build or
> publish it themselves. There are two things to do: **(A) fill in the
> dependencies** and **(B) confirm the paths and identifiers you want to
> change**. Everything else is automatic.

---

## 0. Check what is missing first

```bash
cd Close-Agent-Source
bash build.sh --check
```

`--check` prints every dependency that is still missing (its name, the folder
it belongs in, and the line to fill in) without starting a build. Fill those
in, then run `bash build.sh`.

Every external dependency in the ZIP is an **empty directory plus a README
placeholder**, never a binary:

| Directory (in the ZIP) | State |
|---|---|
| `close-app/resources/python/` | empty (`README-staged.md` placeholder) |
| `close-app/resources/platforms/<target>/python/` | empty (`README.md` placeholder) |
| `close-app/resources/platforms/<target>/webview2/` | empty (optional; needed only for the offline installer) |
| `close-app/resources/webview2/` | empty (`README-staged.md` placeholder) |
| `close-app/resources/cli/` | empty file placeholder (overwritten by build.sh at compile time) |
| `close-app/resources/platforms/*/` | only `README.md` |
| `close-app/resources/tokenizers/*/` | only `README.md` (optional, user-supplied) |

---

## (A) Dependencies to fill in (one file: `build/runtime-manifest.toml`)

Each desktop target only needs **python** (a relocatable CPython); Windows can
optionally also take **webview2**, but only for the **offline installer** -- the
online installer uses `webviewInstallMode = downloadBootstrapper` and fetches
it by itself. `close-cli` / `close-mcp` are `source = "bundled"`, produced by
the build, and need no entry.

| Dependency | Target | Required | What to provide | Where it goes |
|---|---|---|---|---|
| `python` | `macos-aarch64` | yes | CPython 3.12 (arm64) with `bin/python3` | `close-app/resources/platforms/macos-aarch64/python/` |
| `python` | `macos-x86_64` | yes | the same CPython 3.12 version (**x86_64**) | `.../macos-x86_64/python/` |
| `python` | `windows-x86_64` | yes | CPython 3.12 (msvc) with `python.exe` | `.../windows-x86_64/python/` |
| `webview2` | `windows-x86_64` | no | `...InstallerX64.exe`, **offline installer only** | `.../windows-x86_64/webview2/` |
| `python` | `windows-aarch64` | yes | CPython 3.12 (aarch64) | `.../windows-aarch64/python/` |
| `webview2` | `windows-aarch64` | no | `...InstallerARM64.exe` (**not** the X64 one) | `.../windows-aarch64/webview2/` |
| `python` | `linux-x86_64` | yes | CPython 3.12 (glibc, not musl) | `.../linux-x86_64/python/` |
| `python` | `linux-aarch64` | yes | CPython 3.12 (**aarch64**) | `.../linux-aarch64/python/` |
| `python` | `harmonyos-arm64` | no | ohos CPython (no upstream yet; P2) | `.../harmonyos-arm64/python/` |

There are only two ways to provide a source, pick one:

```toml
# 1) A URL: build.sh downloads it into build/.cache/ and extracts it
source = "url:https://github.com/astral-sh/python-build-standalone/releases/download/<tag>/cpython-3.12.x+<date>-aarch64-apple-darwin-install_only.tar.gz"

# 2) A local directory (relative to the project root, or absolute)
source = "dir:/path/to/python"
```

Also fill in `sha256 = "<64 hex chars>"` (`shasum -a 256 <file>`). An empty
value still builds, but `build.sh` warns "not pinned"; pin before publishing.

**The second place for the same fact**: `build/runtime-lock/<target>.json`.
`build.sh` / `build.ps1` call `scripts/check-pin.py <target>` and print
`pin gate: N pinned, M unpinned, K problem(s)`; `CLOSE_REQUIRE_PINNED=1`
(`build.ps1 -Strict`) aborts when M > 0. `source = "bundled"` entries
(close-cli / close-mcp, built by this run) have no upstream to pin and do not
count as unpinned -- an older version counted them, so `ok` was never 0 and the
whole release flow was skipped.

### Recommended sources (all official / upstream)

- Python: `python-build-standalone` (astral-sh) `*-install_only.tar.gz`,
  one for `aarch64-apple-darwin` and one for `x86_64-apple-darwin` on macOS.
- **No inference engine is downloaded** (since 1.0.120 `resources/ollama/` has
  been removed; the manifest has no `dest = "ollama"` entry). A local model is a
  service you run yourself on another port through the same OpenAI-compatible
  endpoint; do not bring `ollama/` back for a "built-in model", because
  `scripts/doc-claims.py` turns red.
- Per-target payloads go under `close-app/resources/platforms/<target>/python/`,
  staged by `build.sh` / `build.ps1` from the `dest` in
  `build/runtime-manifest.toml`; do **not** edit `close-app/resources/python/`
  directly, that is staging output.

---

## (B) Paths and identifiers to change (only these places)

| What you want to change | File | Line |
|---|---|---|
| App name (the .app and DMG names follow) | `close-app/tauri.conf.json` | `"productName"` |
| Bundle ID | `close-app/tauri.conf.json` | `"identifier"` (default `com.close.agent`) |
| Version | root `Cargo.toml` `version` | the single authority; `close-app/tauri.conf.json` and `build/runtime-manifest.toml` must match, checked by `cargo test -p close-core --test build_config` |
| Signing identity | `close-app/tauri.macos.conf.json` | `bundle.macOS.signingIdentity` (`null` = ad-hoc signing, as in this release) |
| Minimum macOS version | `close-app/tauri.macos.conf.json` | `bundle.macOS.minimumSystemVersion` |
| Packager / company name (EULA etc.) | `close-app/licenses/` | replace as you like |
| Add or remove a build target | `build/targets.toml` | `[[target]]` block (only `verified = true` is accepted by build.sh) |

**Places that need no change and hold no personal paths** (since 1.0.104):

- `scripts/build-macos-dmg.sh`: the product name comes from `productName`,
  the version from `Cargo.toml`, the architecture labels from the binary itself
  via `lipo -archs`, and the bundle directory from the caller
  (`CLOSE_TRIPLE` / `CLOSE_BUNDLE_DIR`) -- everything is derived.
- `scripts/build-macos-universal-dmg.sh`: the universal (Intel + Apple
  Silicon) DMG.
- `build.sh`: remaps `$HOME/.cargo` and the project root to `/cargo` and
  `/close-agent-src` with `--remap-path-prefix`, so the built app carries no
  build-machine home path and different machines can produce identical bytes.
- Port `8787`: override with `CLOSE_GUI_PORT`; data directory with
  `CLOSE_CODE_HOME`.
- Models and API endpoints: a built-in default table, all editable in the
  settings UI or `config.toml`, never hardcoded.

---

## 3. Build commands

```bash
# Single architecture (host)
bash build.sh

# Apple Silicon
bash build.sh --target macos-aarch64

# Intel
bash build.sh --target macos-x86_64

# Merge both into one universal DMG (build each first, or add --build)
bash scripts/build-macos-universal-dmg.sh --build
```

Outputs:

```text
target/<triple>/release/bundle/macos/Close Agent.app
target/<triple>/release/bundle/dmg/Close Agent_<version>_<arch>.dmg
target/universal/Close Agent-<version>-universal.dmg      # universal build
```

Post-build self-check (`build.sh` already runs it once):

```bash
lipo -archs "Close Agent.app/Contents/MacOS/close-app"     # must list arm64 and x86_64
"Close Agent.app/Contents/Resources/close-cli/close" --version
"Close Agent.app/Contents/Resources/python/bin/python3.12" -V
codesign --verify --deep --strict "Close Agent.app"
python3 scripts/verify-macos-universal.py "Close Agent.app"
```

> Verifying the x86_64 slice on Apple Silicon needs Rosetta 2; without it,
> `arch -x86_64` returns `Bad CPU type in executable` -- that is a missing
> Rosetta, not a packaging error (`lipo -archs` listing `x86_64` means the
> slice exists).

---

## 3b. Linux artifacts (deb / AppImage)

`tauri.linux.conf.json` sets `targets = ["deb", "appimage"]`, so
`bash build.sh --target linux-x86_64` produces both packages directly;
`build.sh` then calls `scripts/build-linux-packages.sh` to inspect the
package: control fields (Package / Version / Depends must include webkit2gtk),
payload (`/usr/bin/*`, `resources/close-cli/close`, `resources/python/`) and
the `.desktop` file (`Exec` must not be an absolute path). Any mismatch fails
the build instead of surfacing after install.

It can also run alone:

```bash
bash scripts/build-linux-packages.sh --triple x86_64-unknown-linux-gnu --dist dist/
```

Build arm64 on an arm64 machine (or `docker run --platform linux/arm64`):
Tauri has no verifiable Linux cross-compilation path, and a hand-built package
would be untested.

---

## 4. FAQ

| Symptom | Cause / fix |
|---|---|
| `target ... is marked verified = false` | The target has not had a full build yet. After one real build and test, set `verified = true` in `build/targets.toml`, or use `--allow-unverified` for now. `--check` is not blocked by this gate (it builds nothing). |
| `gate1: ... is macOS-only and has no cfg(not(...))` | Neutrality check: a macOS-only item is referenced from shared code. Fix the code, or write the reason into `build/neutral-allowlist.txt` (that list can only shrink; stale entries fail packaging). |
| `gate2: '...' is a macOS-only sandbox mechanism` | An old macOS-only sandbox mechanism appeared in the source package. Entries waiting for removal go in `build/neutral-allowlist.txt`; CHANGELOG and historical handoff files are out of scope (history is not rewritten). |
| `DRIFT ... lock/manifest disagreement` | `python3 scripts/generate-runtime-lock.py --verify` found a lock/manifest mismatch (name, version, dest). Run the generator without `--verify` once. |
| `build.sh --check` says `source = "FILL-ME"` | Part (A) above is not filled in. |
| The app will not open after mounting the DMG | Missing `codesign --force --deep --sign -` (`scripts/build-macos-dmg.sh` already re-signs ad-hoc). |
| `python: cannot run` | The `python` directory holds the wrong architecture (an x86 target needs x86_64 CPython). |
