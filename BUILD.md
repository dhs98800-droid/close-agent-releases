# Building Close Agent from the single source ZIP

This ZIP is the **only** source archive. The same tree builds every supported
platform; nothing is copied per-platform any more. What differs per target lives
in four places, all of them data files rather than scripts:

| What differs | Where it lives |
|---|---|
| Target list, triples, runtime dir names | `build/targets.toml` |
| Runtime binaries (Python, WebView2) | `build/runtime-manifest.toml` |
| Bundle format / OS-specific bundler settings | `close-app/tauri.<os>.conf.json` |
| Actual per-target runtime payload | `close-app/resources/platforms/<target>/` |

---

## 1. TL;DR

**macOS / Linux**

```bash
bash build.sh --check          # tells you exactly what is missing
bash build.sh                  # builds this host
```

**Windows**

```powershell
.\build.ps1 -Check
.\build.ps1
```

Both scripts stop *before* compiling if a required dependency is not configured,
and print the exact `name` + file to edit.

---

## 2. THE PART YOU MUST FILL IN

> **If you read only one section of this document, read this one.**
>
> Dependency quick reference: `docs/DEPENDENCIES.md`.

### 2.1 Build toolchain (installed on the machine, not in the ZIP)

| Dependency | Required for | How to get it |
|---|---|---|
| Rust stable (`cargo`, `rustc`) | everything | <https://rustup.rs> |
| Xcode Command Line Tools | macOS builds | `xcode-select --install` |
| MSVC build tools (Desktop development with C++) | Windows builds | Visual Studio Installer |
| `cargo-tauri` 2.x | desktop bundle (`.app` / `.dmg` / `.exe`) | `cargo install tauri-cli --version '^2'` |
| `zip`, `unzip`, `rsync` | re-packing the source archive | `brew install …` / distro package |

`build.sh --check` verifies the toolchain entries above and the runtime resources,
and names anything absent. It does **not** check `zip` / `unzip` / `rsync`: those are
needed by `scripts/package-source.sh` (re-packing the archive), not by a build.

**No inference engine is bundled.** There is no Ollama payload and no manifest
entry with `dest = "ollama"`; a local model is a server you run yourself.

Rust **crates** are not something you fill in: `Cargo.toml` + `Cargo.lock` define
them and Cargo downloads them. Delete `Cargo.lock` only if you intend to float
dependency versions.

### 2.2 App runtime resources — `build/runtime-manifest.toml`

The ZIP does **not** contain Python or WebView2 (they are hundreds of megabytes
and platform-specific). You must point the manifest at them.

Open `build/runtime-manifest.toml` and look for every entry with:

```toml
source = "FILL-ME"
```

Those are the fill-in points. For each one choose one of:

```toml
# A) you already have the files somewhere
source = "dir:/absolute/path/to/python"

# A') or keep the committed manifest untouched and pass the directory in the
#     environment - the supported way, because it never writes a path from one
#     machine into a tracked file (a release tree was once found carrying
#     source = "dir:/tmp/r21-python", which then failed for everybody else):
#     CLOSE_RUNTIME_SOURCE_PYTHON=dir:/absolute/path/to/python bash build.sh

# B) fetch from a URL (then run scripts/fetch-runtime-resources.*)
source = "url:https://example.com/python-3.12-aarch64.tar.gz"

# C) fetch from your own OSS bucket; CLOSE_OSS_BASE_URL + this key
source = "oss:runtime/windows-x86_64/python-3.12.5.zip"

# D) the build produces it
source = "bundled"      # close-cli and close-mcp only
```

### 2.4 Pinning: `build/runtime-lock/<target>.json` (v1.0.95)

`source = "FILL-ME"` and `sha256 = ""` are allowed **in the source ZIP** — the
ZIP cannot carry third-party binaries, and it does not know which URL you will
use. A **release** must not download an unverified binary, so the resolved answer
lives next to the manifest:

```
build/runtime-lock/macos-aarch64.json
build/runtime-lock/macos-x86_64.json
build/runtime-lock/windows-x86_64.json
build/runtime-lock/windows-aarch64.json
build/runtime-lock/linux-x86_64.json
build/runtime-lock/linux-aarch64.json
build/runtime-lock/harmonyos-arm64.json
```

The five above plus the two macOS files — one per target in `build/targets.toml`.
Nothing is hand-maintained: the generator writes them and `--verify` compares
them field by field.

Each file lists, per resource, the exact `url`, `sha256`, `size`, `arch` and
`dest`. Both downloaders treat it as **authoritative**: when the lock carries a
URL, the manifest is not consulted at all.

* Generate or refresh the skeleton after editing the manifest:
  `python3 scripts/generate-runtime-lock.py`
* Pin a resource you already have (a pin belongs to exactly one platform, so
  `--target` is required):
  ```bash
  python3 scripts/generate-runtime-lock.py \
      --target macos-aarch64 \
      --pin python=/path/to/python-3.12-aarch64.tar.gz \
      --url-prefix https://your-bucket.example.com/runtime/macos-aarch64
  ```
  It records the real SHA-256 and size of that file and the URL it will be
  served from.
* `build/targets.toml` + the manifest + the locks are validated by
  `close-core/tests/build_config.rs`, so a lock can never describe a different
  resource set than the manifest — or the same names with **different versions**,
  which is what had silently happened (every lock said `close-cli` 1.0.107 while
  the manifest said 1.1.3, and the linux lock had no `close-mcp` at all).
* Read-only check, no writes, exit 1 on any disagreement:
  `python3 scripts/generate-runtime-lock.py --verify`

### 2.5 What "pinned" means, and what does not count

`scripts/check-pin.py` is the only implementation of the rule, and `build.sh`,
`build.ps1` and both release workflows all call it:

* `source = "bundled"` is pinned by construction - close-cli / close-mcp are
  compiled by this very build, so there is no upstream archive to pin. Counting
  them as unpinned made the gate impossible to pass (see below).
* a required resource is pinned when the MANIFEST carries a 64-hex sha256 for the
  archive named in its `# Fetched from:` comment. A lock digest, when present,
  must be the same value.
* `required = false` never blocks: a missing optional feature is allowed to
  degrade, which is what the field says.
* one digest shared by two targets that name different archives is an ERROR: a
  copied digest verifies nothing.

Before v3.0.6 the count was `grep -c '"sha256": ""'` over the lock, which always
returned at least the two bundled entries: `CLOSE_REQUIRE_PINNED=1` could never be
satisfied, the Windows release workflow computed `ok=0` on every tag, skipped
every step behind `if: ok == 1`, and finished green with zero artifacts.

**Production builds must refuse unpinned resources.** Either of:

```bash
CLOSE_REQUIRE_PINNED=1 bash build.sh --target macos-aarch64
pwsh scripts/fetch-runtime-resources.ps1 -Target windows-x86_64 -Strict
```

`build.sh --check` prints the lock path and how many resources are still
unpinned, so this is visible before a long compile.

The full list for 1.1.4 (seven targets; `build/runtime-manifest.toml` is the
authority, this table is a map of it):

| Target | `kind` | python | webview2 | close-cli / close-mcp | Notes |
|---|---|---|---|---|---|
| `macos-aarch64` | tauri | required, `bin/python3` | — | compiled | shipped |
| `macos-x86_64` | tauri | required, `bin/python3` | — | compiled | shipped (universal DMG) |
| `windows-x86_64` | tauri | required, `python.exe` | **optional** | compiled | shipped |
| `windows-aarch64` | tauri | required, `python.exe` | **optional** (ARM64 installer) | compiled | drafted; x64 runs under emulation |
| `linux-x86_64` | tauri | required, `bin/python3` | — | compiled | deb + AppImage |
| `linux-aarch64` | tauri | required, `bin/python3` (aarch64) | — | compiled | deb + AppImage, native build only |
| `harmonyos-arm64` | sidecar | **optional** (no upstream ohos build) | — | compiled as a cdylib in P1 | see `build/harmonyos.md` |

`webview2` is optional **by design**: the NSIS installer uses
`webviewInstallMode = downloadBootstrapper`, so WebView2 arrives on the target
machine. Stage the installer only for an **offline** package — the entry stays in
the manifest as an explicit fill-in point, not as a build gate.

`sha256 = ""` means the resource is **not** integrity-checked; the build prints a
warning. Pin it before you publish a release.

You can also skip the manifest entirely and drop the files by hand into
`close-app/resources/platforms/<target>/<name>/`. Each of those directories has a
`README.md` describing the accepted layout.

### 2.3 Where the resources end up

`build.sh` / `build.ps1` stage the selected target's payload into
`close-app/resources/{python,cli,tokenizers,webview2}/` **immediately before**
bundling, then Tauri embeds them:

```
Close Agent.app/Contents/Resources/python/      (macOS, deb/AppImage: /usr/lib/…)
Close Agent.app/Contents/Resources/close-cli/close
Close Agent.app/Contents/Resources/webview2/    (only when an offline package staged it)
```

```
<install dir>\python\                          (Windows)
<install dir>\close-cli\close.exe
<install dir>\webview2\                        (offline installers only)
```

`bundle.resources` in `tauri.conf.json` names each of those four directories, so
every build creates them even when empty — a Tauri resource glob that points at a
missing path fails the bundle.

Staging is idempotent and destructive on purpose: a Windows build can never leave
Windows binaries inside the macOS resource path.

---

## 3. Step-by-step: macOS

```bash
# 0. one-time
xcode-select --install
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
cargo install tauri-cli --version '^2'

# 1. configure the runtime dependencies (edit the file, not the script)
$EDITOR build/runtime-manifest.toml     # replace every "FILL-ME"

# 2. validate
bash build.sh --check

# 3. build (compiles CLI + MCP, then the .app, then the .dmg)
bash build.sh --target macos-aarch64      # or macos-x86_64

# 4. optional: ONE DMG for both Mac families (Apple Silicon + Intel)
bash scripts/build-macos-universal-dmg.sh --build
```

Output:

```
target/aarch64-apple-darwin/release/bundle/macos/Close Agent.app
target/aarch64-apple-darwin/release/bundle/dmg/Close Agent_<version>_aarch64.dmg
target/universal/Close Agent-<version>-universal.dmg      # universal build only
```

The universal script refuses mixed app versions and failed `lipo` merges. Before
creating the DMG, `scripts/verify-macos-universal.py` requires arm64 + x86_64 in
every core executable (app, CLI, Python and Ollama entry points). Official Ollama
Intel dylibs and arm64 `mlx_metal_*` slices are allowed only at their documented
paths. Evidence is written to
`target/universal/Close Agent-<version>-universal-verification.json`.

The DMG is produced by `scripts/build-macos-dmg.sh`, which does **not** rely on
Finder/AppleScript automation (that path is flaky on headless or locked-screen
machines).

### Code signing / notarization (optional, manual)

```bash
codesign --deep --force --options runtime \
  --sign "Developer ID Application: Your Name (TEAMID)" \
  "target/aarch64-apple-darwin/release/bundle/macos/Close Agent.app"

xcrun notarytool submit "…/Close Agent_1.0.75_aarch64.dmg" \
  --apple-id you@example.com --team-id TEAMID --password "@keychain:AC_PASSWORD" --wait
xcrun stapler staple "…/Close Agent_1.0.75_aarch64.dmg"
```

Unsigned builds are ad-hoc signed by Tauri and run locally.

---

## 4. Step-by-step: Windows

```powershell
# 0. one-time
#    install Rust (MSVC toolchain) from https://rustup.rs
#    install Visual Studio Build Tools with "Desktop development with C++"
cargo install tauri-cli --version '^2'

# 1. configure the runtime dependencies
notepad build\runtime-manifest.toml     # replace every "FILL-ME"

# 2. validate
.\build.ps1 -Check

# 3. build
.\build.ps1 -target windows-x86_64
```

Output:

```
target\x86_64-pc-windows-msvc\release\bundle\nsis\Close Agent_1.0.75_x64-setup.exe
```

PowerShell execution policy:

```powershell
powershell -ExecutionPolicy Bypass -File .\build.ps1
```

> **Cross-compiling Windows from macOS is not supported.** Earlier releases did it
> with `cargo-xwin`, which needs a resource compiler (`llvm-rc`) that is not part
> of a stock toolchain and produces a build nobody can reproduce. Build Windows
> on Windows.

---

---

## 4b. Step-by-step: Linux (x86_64 and aarch64)

The Linux chain used to be declared and unbuildable: the shared
`tauri.conf.json` says `bundle.targets = ["app"]`, which Linux has no target
for, and nothing produced or checked a `.deb`. Since 1.1.3:

* `close-app/tauri.linux.conf.json` — `targets = ["deb", "appimage"]`, the deb
  dependencies, the AppImage profile, and the icon set;
* `close-app/linux/close-agent.desktop` — the desktop entry template;
* `scripts/build-linux-packages.sh` — opens the artifacts and refuses a package
  that installs no desktop entry, carries no `close-cli`, or advertises a
  version that is not this one.

Host packages (Debian/Ubuntu names; arm64 needs the arm64 flavour of the same):

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev \
                 libayatana-appindicator3-dev libsoup-3.0-dev pkg-config \
                 build-essential file binutils
```

Build:

```bash
bash build.sh --check --target linux-x86_64      # names every missing resource
bash build.sh --target linux-x86_64              # -> deb + AppImage
bash scripts/build-linux-packages.sh --triple x86_64-unknown-linux-gnu
```

Output:

```
target/<triple>/release/bundle/deb/*.deb
target/<triple>/release/bundle/appimage/*.AppImage
target/<triple>/release/bundle/SHA256SUMS
```

`build.sh` calls the verification script itself on a Linux host, so a broken
package fails the build instead of the install.

**arm64:** build it on arm64 (native machine or
`docker run --platform linux/arm64`). Tauri has no supported cross path for a
Linux bundle — the WebKitGTK sysroot is host-architecture — and a cross-linked
artifact is untestable, which is exactly the "green build, broken install" the
rest of this document exists to prevent.

## 5. What the build actually does

`build.sh` / `build.ps1` run the same six phases:

1. **Toolchain** — verify `cargo`, `rustc`, the OS SDK and `cargo-tauri`; add the
   Rust target if missing.
2. **Runtime resources** — read the manifest for this target and print every
   entry as `compiled` / `from dir` / `present` / **MISSING**. Exit code 2 with
   instructions if a required entry is unresolved.
3. **Stage** — copy the target payload into `close-app/resources/`.
4. **Compile CLI + MCP** — `cargo build --release --locked -p close-cli -p close-mcp`
   and copy the two binaries into `close-app/resources/cli/`.
5. **Bundle** — `cargo tauri build --target <triple>`. Tauri merges
   `tauri.conf.json` with `tauri.<os>.conf.json`.
6. **Report** — print artifact paths (and produce the DMG on macOS).

Nothing in that sequence hard-codes a platform path in a shell script: the paths
come from `build/targets.toml`, and the platform-specific binary discovery is in
`close-core/src/runtime_locator.rs`.

---

## 6. Adding a new target

1. Add a `[[target]]` block in `build/targets.toml`. **All** of `id`, `kind`,
   `verified`, `os`, `arch`, `triple`, `runtime_dir`, `tauri_os`,
   `bundle_output`, `artifact_hint`, `runtime_profile` are required;
   `cargo test -p close-core --test build_config` fails when one is missing.
2. **No script edit.** `build.sh` and `build.ps1` read `triple` from that block
   (`target_field` / the block regex). They used to keep their own copy of the
   mapping, which is how a target ends up building another platform's triple.
3. Create `close-app/resources/platforms/<runtime_dir>/README.md`.
4. Add the runtime entries to `build/runtime-manifest.toml` with the new target id
   and regenerate the locks: `python3 scripts/generate-runtime-lock.py`, then
   `--verify` to prove they agree.
5. If the bundle format differs, add `close-app/tauri.<os>.conf.json` (the Tauri
   CLI merges it automatically; `.linux.` and `.windows.` exist, `.macos.` sets
   signing).
6. Run `bash build.sh --check --target <id>`: it must either pass or name exactly
   the resource you have not supplied yet.
7. Only after a real build **and install test** set `verified = true`.

Do **not** create a second source archive for the new platform. A target with
`kind = "sidecar"` (HarmonyOS NEXT) is documented in `build/harmonyos.md`: it has
no Tauri bundle at all, so it needs its own packaging toolchain, not a new conf.

> Be honest about support: `macos-x86_64` was declared in `targets.toml` long
> before it existed; v1.0.103 builds it end-to-end (app, CLI/MCP, bundled
> x86_64 Python) and ships it inside the universal DMG, so it is marked
> `verified = true`. Verify the x86_64 slice with `lipo -archs`; running it
> locally needs Rosetta 2 on Apple Silicon.

---

## 7. Tests

```bash
cargo test --workspace            # all crates
cargo test -p close-core          # core only
cargo test -p close-core --test build_config   # targets / manifest / locks
cargo clippy --workspace --all-targets
node --test close-gui/web/tests/*.test.js
python3 -m unittest scripts/tests/test_universal_verifier.py
```

Build-configuration and neutrality checks (all read-only):

```bash
cargo test -p close-core --test build_config        # 7 assertions over the three files
python3 scripts/generate-runtime-lock.py --verify   # lock vs manifest, field by field
bash scripts/package-source.sh /tmp/out             # runs verify-source-package.py too
python3 scripts/verify-source-package.py /tmp/out/Close-Agent-Source-1.1.4.zip
```

`verify-source-package.py` carries two neutrality gates fed by
`build/neutral-allowlist.txt`: a `#[cfg(target_os = "macos")]` item with no
`#[cfg(not(...))]` counterpart, and any mention of the macOS-only system sandbox
mechanism (the exact patterns live in the verifier, so this document does not
repeat them — repeating them here would itself be a hit).
Allowlist entries carry a reason and **must be deleted together with the code** —
an entry that stops matching fails the gate, so the list can only shrink.

For real WebView lifecycle coverage, run `close-gui` with isolated config/data,
then execute `close-gui/web/tests/lifecycle_browser.js` through the Browser
`run_script` action. It covers live/replay races, idempotent tool cards,
cross-session filtering and the custom-vendor UI without model credentials.

The suite must grow, never shrink: no test may be deleted, `#[ignore]`d or
conditionally skipped to make a build go green (invariant I7).

---

## 8. Rebuilding the source ZIP

```bash
bash scripts/package-source.sh /path/to/output-dir
# -> Close-Agent-Source-<version>.zip
```

The archive has a single top-level directory `Close-Agent-Source-<version>/` and
excludes build output, `.git`, the resource cache and any staged runtime
binaries. Runtime dependencies stay described by the manifest, not baked in.
The fill-in checklist for whoever repackages it lives in
`docs/DEPENDENCIES.md`.

The packaging script runs the verifier on its own output; a neutral archive is
one where every third-party binary is still a `FILL-ME`, no `url:`/`sha256` has
leaked into `build/runtime-lock/`, and the two neutrality gates pass. Those gates
are the reason a platform-specific shortcut cannot quietly land in a patch: they
are checked at packaging time, not reviewed by eye.

---

## 9. Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| `Build stopped: runtime resources are not configured` | a manifest entry is still `FILL-ME` | edit `build/runtime-manifest.toml`; the message names each entry |
| `cargo-tauri not found` | tauri CLI missing | `cargo install tauri-cli --version '^2'` |
| `Xcode Command Line Tools missing` | no developer tools | `xcode-select --install` |
| `error: linker 'cc' not found` | same | same |
| DMG step failed, `.app` fine | Finder automation unavailable | the `.app` is valid; run `bash scripts/build-macos-dmg.sh` again |
| App starts but Python/Ollama features are off | resources missing at runtime | confirm `Contents/Resources/python` / `ollama` are non-empty |
| CLI button says it cannot find the binary | CLI not staged | `close-app/resources/cli/` must contain `close` / `close.exe` |


---

## Tokenizer vocabulary (optional, recommended)

Context budgeting counts tokens with a byte-level BPE vocabulary. Without one it
falls back to a calibrated estimate and the settings panel says
`estimate (no vocabulary installed)` — traffic still works, the numbers are just
approximate.

To get exact counts, stage a HuggingFace-format `tokenizer.json` at:

```
tokenizers/<family>/tokenizer.json
```

`<family>` is matched against the model id (anything containing `the pinned model family` uses
`the pinned model family/`). The app searches, in order: `$CLOSE_TOKENIZER_DIR`, the config
root, the data root, and the app bundle's `Resources/tokenizers`.

The manifest already pins one tokenizer vocabulary:

```toml
[[runtime]]
name = "tokenizer-vocabulary"
target = "*"                      # every platform
source = "url:<pinned vocabulary source in build/runtime-manifest.toml>"
sha256 = "621ac2e32d0dba658404412318818aaa8ce8cda492e59830109d8da6b517fb41"
size = 7847652
required = false                  # an optimisation, never a build gate
dest = "tokenizers/<family>"
```

`scripts/fetch-runtime-resources.sh` (or `.ps1`) downloads and verifies it;
`huggingface.co` is unreachable in some networks, and `hf-mirror.com` serves the
same bytes under the same digest.

Adding another vendor is one `[[runtime]]` entry plus a directory — no code
change. The count is exact for the installed vocabulary and a close approximation elsewhere.

---

## Thinking-control probe (v1.0.96)

Close Agent ships a static table of thinking dialects, but a vendor can release
a model — or change which `effort` values it accepts — at any time. So the app
also *measures* the endpoint.

At startup, ~2.5 s after the window is up, a background thread takes every
distinct `(base_url, model)` from your profiles and sends a handful of
`max_tokens: 1` requests, each carrying one candidate thinking parameter
(`reasoning_effort`, `thinking{type}`, `enable_thinking`, `thinking_budget`,
`thinking{budget_tokens}`, `reasoning{effort}`, `thinking_config{...}`). The
first one the endpoint accepts is recorded, together with the exact effort tiers
it took. Results live in `~/.close-code/thinking_probe.json` for seven days.

What this buys you:

* a model released after this build still gets a working intensity dropdown;
* a relay that silently drops the field is detected instead of pretending;
* vendors that accept `low|high` but reject `medium` show exactly two tiers.

Controls:

| Env var | Effect |
|---|---|
| `CLOSE_DISABLE_PROBE=1` | never probe; use the static table only |
| `CLOSE_API_TOKEN=<value>` | pin the HTTP API token (headless runs, scripted tests) |
| `CLOSE_NO_BROWSER=1` | do not open the default browser when `close-gui` starts (headless tests) |

Local endpoints (`127.0.0.1`, `localhost`, `:11434`) are never probed — their
dialect is already known from the port.
