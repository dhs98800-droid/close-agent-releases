# scripts/ -- automation scripts (fetch resources, package, produce locks)

> Top-level map: `../AGENT_ATLAS.md`; build entry points live at the repo root: `build.sh` / `build.ps1`

| Script | What it does |
|---|---|
| `fetch-runtime-resources.sh` / `.ps1` | Fetch `url:`/`dir:` sources (Python, WebView2, ...) into the cache according to `build/runtime-manifest.toml`; `close-cli`/`close-mcp` with `source = "bundled"` are produced by the build itself and skipped here (resources in the source package are empty placeholders, so the build only works with this step; since 1.0.120 there is no Ollama to fetch) |
| `generate-runtime-lock.py` | Generate/update `build/runtime-lock/<target>.json` (URL + SHA256 pinned) |
| `build-macos-dmg.sh` | macOS: deep ad-hoc re-sign the `.app` produced by `build.sh`/`cargo tauri build` -> `ditto` package -> set volume icon -> `hdiutil` DMG (resources come from `bundle.resources` in `tauri.conf.json`; this script does not stage binaries) |
| `map-check.py` | Reconcile `AGENT_ATLAS.md` against the real directory tree, workspace members and tool table; map drift exits non-zero |
| `build-windows-cross.sh` | Cross-compile `x86_64-pc-windows-msvc` on macOS/Linux (needs clang-cl / lld-link / llvm-lib / llvm-rc) |
| `package-source.sh` | Produce the neutral source ZIP (strip personal paths and platform binaries, replace resources with 0-byte placeholders + README) |

## Gates (also run by the CI `static-gates` job; no compiler or network needed)

| Script | What it does | When it turns red |
|---|---|---|
| `platform-audit.py` | Scan platform-only APIs for a `cfg` guard | Any direct use of `std::os::unix` / `libc::` etc. without a guard |
| `doc-claims.py` | Document claims vs code: sandbox and default features in `close-core/Cargo.toml`, bundled resources vs `runtime-manifest.toml`/`resources`/`bundle.resources`, version numbers on the install page | A document contradicts the code (writing the wrong claim back turns it red; unit tests in `tests/test_doc_claims.py`) |
| `verify-source-package.py` | Two gates on the neutral source package (macOS-only cfg pairs, no single-platform sandbox mechanism) + leaked personal paths / binaries | The package carries something it must not, or an allowlist entry goes stale |

## Notes

- macOS **cannot build the NSIS installer** (no makensis/wine); it only produces the portable ZIP. The real installer must be built on Windows with `build.ps1`.
- Cross-compilation only verifies PE structure and resources; it **has not been run on a real Windows machine**.
