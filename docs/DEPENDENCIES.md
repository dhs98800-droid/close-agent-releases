# Dependencies & the data boundary (W3.2)

This document is explicit about what ships inside the installer and what does
not, and how the app works with **zero network** except the one-time model fetch.

## The boundary: data vs dependency

| Kind | Ships in the installer? | Why |
|---|---|---|
| **Runtime dependencies** (below) | **Yes** | Required to run at all; sizes are bounded. |
| **Model weights** | **No** — they are *data* | A 2B model is ~1.3 GB, a 9B is ~5.6 GB; unbounded, so they are not bundled. |

Model weights are downloaded or imported once and then live locally. **Everything
except the first model acquisition runs with no network.**

## Offline model import

**This section used to describe `close_core::ollama`**: a bundled engine that took a
`.gguf` and ran `ollama create` against the copy inside the installer. v1.0.120
removed the bundled engine and the module went with it - grep `close_core::ollama`
in this tree and nothing matches - so there is no in-app GGUF import today, and
`build/win/pack-models.ps1`, which this page pointed at for an "offline model pack",
does not exist either.

What works, and what "offline" means now:

1. Run the model server yourself (Ollama, LM Studio, llama.cpp, vLLM, SGLang,
   LocalAI, MLX, Jan) on a machine you control - including this one.
2. Point Close at it as an OpenAI-compatible endpoint (`base_url`, e.g.
   `http://127.0.0.1:11434/v1`).
3. Close then fetches nothing at run time: no weights, no engine, no vocabulary.

An air-gapped machine needs that server installed from your own media. That is a
choice for that machine; this installer does not make it.

## Bundled runtime dependencies (Windows)

| Component | Where | Source | License |
|---|---|---|---|
| Close `close.exe` (agent core, CLI, GUI server) | app dir + `resources/close-cli/close.exe` | this repo | MIT OR Apache-2.0 |
| WebView2 runtime | installed by NSIS `offlineInstaller` | Microsoft Evergreen | Microsoft EULA |
| CPython 3.12.14 (**python-build-standalone**, full stdlib + tkinter + venv) | `resources/python/` | astral-sh/python-build-standalone (`install_only`, x86_64-pc-windows-msvc) | PSF-2.0 |
| SQLite | static via `rusqlite` `bundled` | sqlite.org | Public domain |
| C runtime | static via `+crt-static` | MSVC | Microsoft |

No system Python, Node, VC++ redistributable, or WebView2 install is required.

**No inference engine is bundled.** v1.0.120 removed `resources/ollama/`, and the
staging manifest has no entry with `dest = "ollama"`; `build/README.md` and
`scripts/doc-claims.py` both refuse a tree that puts one back. A "local model"
here means a server you run yourself (Ollama, LM Studio, llama.cpp, vLLM, ...)
reached over its HTTP endpoint like any other provider - nothing is downloaded
into the bundle for it.

## SBOM

Generate a machine-readable dependency list at build time:

```powershell
cargo metadata --format-version 1 --all-features > docs/evidence/sbom.cargo.json
```

Licenses per crate can be derived with `cargo license` or `cargo-deny` if
installed. The table above lists the *runtime* dependencies; the SBOM covers the
*Cargo* dependency graph.

## LSP

LSP servers (`rust-analyzer`, `gopls`, `clangd`, `typescript-language-server`,
`pyright`) are **not bundled**. If none is present, `find_symbol` /
`find_references` **fall back to text search automatically** and never crash
(`close-lsp` `detect_server` + `QUERY_TIMEOUT` = 5 s per query; `CLOSE_LSP=0` disables).
