# build/ -- Build dependency manifest (owns "where non-Rust binary resources come from")

Everything the release needs -- Python / tokenizer vocabulary / close-cli / close-mcp / WebView2 -- is registered here.
(Since 1.0.120 there is **no Ollama entry**: the installer no longer bundles an inference engine, see `../close-gui/src/boot.rs:363-365`.)
**One source ZIP builds every platform** thanks to these three files.

> Parent guide: `../AGENT_ATLAS.md`  Process details: `../BUILD.md`

| File | Purpose |
|---|---|
| `runtime-manifest.toml` | The single resource list. Each `[[runtime]]`: `name` / `target` / `version` / `source` (`dir:`, `url:`, `bundled`) / `sha256` (empty = unpinned version, warns) / `required`. Any entry marked `FILL-ME` must be filled first, otherwise `build.sh` / `build.ps1` aborts and tells you which entry is missing. |
| `targets.toml` | Supported build targets: decides which `close-app/resources/platforms/<runtime_dir>/` to stage, which `tauri.<os>.conf.json` to apply, and which Cargo target triple to pass. |
| `runtime-lock/<target>.json` | Pinned dependency URLs + SHA256 per platform. Consistency with the manifest is checked by `scripts/generate-runtime-lock.py --verify`; pin status is decided by `scripts/check-pin.py <target>` (entries with `source = "bundled"` do not count as unpinned). |

## A clean checkout is not "ready to build" (by design, not broken)

In the source package python's `source` is `FILL-ME`, so on a clean checkout:

    bash build.sh --check --target macos-aarch64
    -> exit 2, prints MISSING python (required)

(For the raw output see the evidence directory in the development tree; it is not shipped with the source package.)
The same run first prints the pin gate result (`pin gate: 3 pinned, 0 unpinned`):
"resource not filled in" and "resource not pinned" are two different things; exit 2 comes from the former.

Two ways that do not touch version-controlled files:

1. `bash scripts/fetch-runtime-resources.sh --target macos-aarch64` (reads manifest/lock, verifies sha256 in strict mode)
2. `CLOSE_RUNTIME_SOURCE_PYTHON=dir:/abs/path/to/python bash build.sh`

**Do not** edit `build/runtime-manifest.toml` just to compile: one release tree once shipped like that with
`source = "dir:/tmp/r21-python"`, and it would not build on another machine.

## What to change when adding a platform / bumping a version

1. Add a `[[target]]` in `targets.toml`.
2. Fill in that target's `source` and `sha256` in `runtime-manifest.toml`.
3. Regenerate `runtime-lock/<target>.json` with `../scripts/generate-runtime-lock.py`.

> The source package deliberately contains no binary resources: `close-app/resources/` keeps only `platforms/` and placeholder READMEs
> (currently `tokenizers/`, `webview2/`); `python/` is fetched by `build.sh` from the `source` in
> `build/runtime-manifest.toml` (you can also run
> `../scripts/fetch-runtime-resources.sh` / `.ps1` first to populate the cache); `cli/` is produced by the build itself
> (it is `source = "bundled"` in the manifest). `resources/ollama/` does not exist and should not be brought back
> (no Ollama engine since v1.0.120).
