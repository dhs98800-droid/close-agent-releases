# macOS arm64 runtime resources

Put the **macOS Apple Silicon** runtime dependencies for this target here.
Each one is a subdirectory whose name matches the `dest` field in
`build/runtime-manifest.toml`:

```
platforms/macos-aarch64/
└── python/          -> dest = "python"    (required)
```

`close-cli` and `close-mcp` are **not** here: they are compiled from source by
the build. There is no `ollama/` directory any more — the app stopped shipping an
inference engine in 1.0.120 (`close-gui/src/boot.rs:363-365`), so
`build/runtime-manifest.toml` has no entry with `dest = "ollama"`. A payload put
there would be staged by nothing and loaded by nothing.

---

## python/ — relocatable CPython 3.12 for arm64

Must contain `bin/python3` at its top level.

Recommended source: **python-build-standalone** (astral-sh). Pick the asset
named `cpython-<version>+<date>-aarch64-apple-darwin-install_only.tar.gz` and
extract it so that `python/bin/python3` exists.

Setting it through the manifest instead of copying files:

```toml
source = "dir:/absolute/path/to/python"
# or
source = "url:https://github.com/astral-sh/python-build-standalone/releases/download/.../cpython-3.12.x+YYYYMMDD-aarch64-apple-darwin-install_only.tar.gz"
```

## ollama/ — deliberately absent (2026-12-13)

This section used to say "must contain the `ollama` executable at its top level
(required)". That contradicted the code: 1.0.120 removed the bundled engine, the
DMG dropped ~600 MB, and `close-app/tauri.conf.json` no longer lists an
`ollama` bundle resource. Local models are OpenAI-compatible servers the user
runs (Ollama 11434/11435, LM Studio 1234/5001, llama.cpp, vLLM …); the app only
probes them (`close_core::endpoint`). Do not stage an engine here.

---

## Checking your work

From the repository root:

```bash
bash build.sh --check              # exits 2 and lists everything still missing
bash build.sh --target macos-aarch64
```

`--check` never compiles: it verifies the toolchain and the runtime layout, so
it is safe to run as often as you like while filling these directories in.
