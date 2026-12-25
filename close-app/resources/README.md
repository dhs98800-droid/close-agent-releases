# `close-app/resources/` — staged runtime payloads

This directory holds the **third-party runtimes that are packaged into the
installer**, not Rust source. They are large and platform-specific, so the source
package ships them EMPTY (a placeholder per directory) and the build fills them
in.

## The layout (current)

| Staged directory | Why it exists | Written by |
|---|---|---|
| `resources/python/` | the CPython payload, when this target has one | `build.sh` / `build.ps1`, from `source` in `build/runtime-manifest.toml` |
| `resources/cli/` | `close` + `close-mcp` | the same build, from the crates in this repo |
| `resources/tokenizers/` | optional user-supplied vocabularies | copied by the user, never fetched by the build |
| `resources/webview2/` | optional offline WebView2 bootstrapper | the same build, on Windows only |
| `resources/platforms/<target>/` | where a payload is PUT before staging: one directory per target id in `build/targets.toml` | you, or `scripts/fetch-runtime-resources.sh` |

The mapping into the app is `bundle.resources` in `close-app/tauri.conf.json`;
what gets staged where is `dest` in `build/runtime-manifest.toml`.

**Staging is destructive inside this directory.** `build.sh` (and `build.ps1`)
delete `resources/<dest>` before copying into it, so `dest` is validated
first (`scripts/validate-runtime-dest.sh`: non-empty, no `..`, not absolute,
and the resolved path still inside this directory). A `dest` of `.` or `../..`
is refused instead of deleting something that is not a payload.

## There is no bundled inference engine

v1.0.120 removed `resources/ollama/` and `build/runtime-manifest.toml` has no
entry with `dest = "ollama"`. Do not recreate it: `scripts/doc-claims.py`
fails on a doc that claims it, and `scripts/verify-source-package.py` fails on a
package that stages it. A local model is a server you run yourself, reached over
its HTTP endpoint.

## How to fill in the Python payload

Two supported ways; neither edits a tracked file:

1. Download it where the manifest says: `bash scripts/fetch-runtime-resources.sh
   --target <target>` (or the `.ps1` twin). It reads the manifest and the lock,
   verifies the sha256 in strict mode, and stages the result under
   `platforms/<target>/`.
2. Point the build at a directory you already have:

   `CLOSE_RUNTIME_SOURCE_PYTHON=dir:/absolute/path/to/python bash build.sh`

   (name uppercased, `-` becomes `_`). This override exists so a build never
   has to write a path from one machine into the committed manifest; a release
   tree was once found carrying `source = "dir:/tmp/..."`, which then failed for
   everybody else.

## Why the empty placeholders must stay

`tauri-build` validates that every path in `bundle.resources` exists, and one
missing path panics the whole build:

    failed to run tauri-build: resource path 'resources/python' doesn't exist

So the source package ships the directories empty rather than absent. The
placeholders are not payloads: `scripts/doc-claims.py` ignores zero-byte files
when it decides what a bundle "ships".

## How the payload is found at runtime

Python: `close-core/src/ast_scan.rs` -> `bundled_python()`

- Windows: `<exe_dir>/python/python.exe`
- Others: `<exe_dir>/python/bin/python3`
- otherwise it falls back to the system `python` / `py` / `python3`.

> Known limitation, unchanged by the packaging work: inside the macOS `.app` the
> executable lives in `Contents/MacOS/` while the resources land in
> `Contents/Resources/`, so `bundled_python()` does not find the staged copy
> and falls back to the system interpreter. Fixing it means changing the mapping in
> `tauri.conf.json` and the lookup in `ast_scan.rs` together.
