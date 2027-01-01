# close-app -- Desktop shell and packaging (owns "window, IPC, installers, embedded resources")

Tauri 2 application shell: opens the window, loads `http://127.0.0.1:<port>`, registers IPC commands,
permissions (capabilities/ACL), embeds python/cli resources, and produces `.app` / `.dmg` / NSIS.

> Parent guide: `../AGENT_ATLAS.md`

## Key files

| File | Content |
|---|---|
| `src/main.rs` / `src/lib.rs` | Entry point and Tauri builder, `generate_handler!` command table |
| `build.rs` | **ACL command table declaration** (`tauri_build::Attributes...commands(&[...])`) |
| `capabilities/default.json` | Permissions: `allow-api-port` / `allow-pick-directory` / `allow-pick-gguf` / `allow-open-cli-terminal`, `core:window:allow-start-dragging`, macOS-only `remote.urls: ["http://127.0.0.1:*"]` |
| `tauri.conf.json` (+ `.macos` / `.windows` variants) | Version, bundle, resource mapping |
| `resources/` | `tokenizers/`, `webview2/`, `platforms/<target>/` are in tree; `python/`, `cli/` are produced by `build.sh` at build time (no `ollama/` since v1.0.120) |
| `entitlements.plist` / `icons/` / `licenses/` | macOS entitlements, icons, licenses |
| `scripts/` | Resource fetch scripts such as `fetch-python.*` (no bundled engine since v1.0.120) |

## Most common pitfalls

- Once `build.rs` declares the app manifest, **every** command in `generate_handler!` must be
  allowed by the ACL, otherwise the frontend gets `Command xxx not allowed by ACL`.
- Adding or removing a Tauri command -> `build.rs` and `capabilities/default.json` **must change together**.
- Runtime resource paths must match: macOS `Contents/Resources/python/bin/python3`,
  Windows `<exe dir>\python\python.exe`.
  No inference engine is bundled since v1.0.120; local models are started by the user and attached by base URL.
- Python uses python-build-standalone; **do not** use the CPython embeddable zip (it lacks site-packages).

## Build

```bash
bash build.sh          # repository root, the only entry point
cd close-app && cargo tauri build   # when building only the Tauri part
```
