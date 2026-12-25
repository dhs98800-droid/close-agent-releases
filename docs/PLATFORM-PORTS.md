# Platform boundaries — what may differ per platform, and what may not

Close Agent ships as **one source tree** that builds on macOS and Windows. The
differences between the two are deliberately confined to a handful of modules so
that a change in one platform cannot silently break the other.

Invariant **I9**: shared crate code is shared; any genuine platform divergence is
listed here, has a platform-specific implementation, and is verified on both
sides. Never delete a correct platform implementation just to make the trees
"look the same".

---

## 1. The three shared boundaries

Business logic must call these instead of building its own platform logic.

### 1.1 `close-core/src/paths.rs` — AppPaths

Owns every user-visible location: config root, data root, undo store, trash,
database, attachments, plans, `self_evolve` tools, plugins.

```rust
close_core::paths::config_root()          // ~/.close-code          (CLOSE_CODE_HOME)
close_core::paths::data_root()            // win: %LOCALAPPDATA%\Close   posix: ~/.local/share/close
close_core::paths::journal_dir(task)      // <data>/close_journal/<task>
close_core::paths::trash_dir(task)        // <data>/close_trash/<task>
close_core::paths::database_path()        // <data>/close.db
close_core::paths::attachments_dir()
close_core::paths::plans_dir()
```

**Do not** move these paths to `~/Library/Application Support` or
`%APPDATA%\Roaming`. The current values are a compatibility contract: every
existing undo manifest references absolute paths inside them. A migration would
invalidate history. Changing a path requires a migration + rollback plan first.

### 1.2 `close-core/src/path_policy.rs` — sensitive paths and path identity

```rust
path_policy::refusal(path)      // Some(SystemDirectory | Credentials) => refuse
path_policy::identity_key(path) // two paths with the same key are one file
path_policy::same_file(a, b)
path_policy::is_case_sensitive_fs()
```

* Every file tool uses `refusal()`. A tool with its own private list is a bug
  (that is exactly what B-06 was).
* `identity_key` folds case only where the filesystem does. On Linux and
  case-sensitive APFS, `Foo.rs` and `foo.rs` are two different files.
* Refusal never prompts. It returns a reason and the caller reports it.

### 1.3 `close-core/src/runtime_locator.rs` — bundled executable discovery

```rust
runtime_locator::close_cli()      // RuntimeResolution { path, searched }
runtime_locator::close_mcp()
runtime_locator::ollama()
runtime_locator::python()
runtime_locator::exe_name("close") // "close" | "close.exe"
```

Search order includes the flat layout, `<exe_dir>/resources/close-cli/`, and the
macOS bundle layout `<exe_dir>/../Resources/close-cli/`. A miss returns the full
list of attempted paths so the error message is actionable.

---

## 2. Files allowed to contain `cfg(target_os = …)`

This is the complete list. Anything not here should call one of the modules above.

| File | Why it is platform-specific |
|---|---|
| `close-core/src/paths.rs` | the only place the data/config roots are chosen |
| `close-core/src/path_policy.rs` | case-sensitivity rule, system directory list |
| `close-core/src/runtime_locator.rs` | executable names, bundle layout, target triple |
| `close-core/src/process_registry.rs` | process-group kill (`kill -9 -pid` vs `taskkill /F /T`) |
| `close-core/src/tools/run_shell.rs` | `sh -c` vs `cmd /C`, process group creation |
| `close-core/src/tools/python_exec.rs` | interpreter path, env separator |
| `close-core/src/tools/screenshot.rs` | OS screenshot APIs |
| `close-core/src/tools/browser.rs` | browser discovery and launch flags |
| `close-core/src/hardware.rs` | CPU/GPU inventory |
| `close-core/src/platform.rs` | the ONE place a platform-wide capability answer is decided (`Os::current`); everything else asks it instead of testing `cfg` |
| `close-app/src/lib.rs` | window chrome, terminal launch |
| `close-gui/src/server/routing.rs` | CLI launch mode (`CREATE_NEW_CONSOLE` vs `open -a Terminal`) |
| `close-app/tauri.macos.conf.json` | macOS bundle settings |
| `close-app/tauri.windows.conf.json` | Windows bundle settings + WebView2 install mode |
| `close-app/tauri.linux.conf.json` | Linux bundle settings: deb + AppImage targets, desktop entry, category |

If you add a file to this list, add it here **and** explain why the shared
abstraction cannot express the difference.

**A scanner must look for two forms of `cfg`, not one.** Attribute form
(`#[cfg(target_os = "macos")]`) and *runtime macro* form
(`cfg!(any(windows, target_os = "macos"))`). `path_policy.rs` uses only the
runtime form — in `identity_key` and `is_case_sensitive_fs` — so a
`#[cfg]`-only grep reports "no platform branch in this file", which is wrong.

**A branch is only half a port.** Every `cfg` that selects a platform
implementation must have a `not(...)` partner that is either a real
implementation or an *observable* degradation. Observable means: the platform
reports the capability as unavailable through `close-core/src/platform.rs`
(`GET /api/platform`, `html[data-platform]`, `__CAPS__`), the UI can explain
it, and any tool returns the `unsupported_platform` code. A silent no-op is
not an acceptable port.

### 2.1 What a "correct platform difference" is NOT

Windows and Linux draw a native title bar instead of a macOS overlay. That is
the platform behaving correctly, not a missing feature, and it is recorded as
`WindowChrome::Native` rather than being "fixed" into a fake overlay. Do not
turn an equivalent behaviour into work.

---

## 3. What must stay identical on both platforms

| Area | Constraint |
|---|---|
| Tool names, parameter schemas, output structures | invariant I8 — additive keys only, never a rename |
| Undo semantics (pre-image before write) | invariant I2 |
| Trash semantics (deletes are recoverable) | invariant I2 |
| `self_evolve` native `cdylib` loading | invariant I3 — do not degrade to WASM-only |
| Tool manual injection into the system prompt | invariant I4 |
| SQLite + FTS5 storage | invariant I6 |
| The existing test suite | invariant I7 — grows, never shrinks |
| Card/flow motion tokens and tool-card animation | invariant I5 |

---

## 4. Target support status

The table below mirrors `verified` in `build/targets.toml`, which is what
`build.sh` / `build.ps1` actually enforce: an unverified target is refused
unless you pass `--allow-unverified`. "Declared" means the slot exists;
"verified" means somebody built it end to end and shipped it.

| Target | Declared | verified | Notes |
|---|---|---|---|
| `macos-aarch64` | yes | true | reference platform; the only target with a pinned Python digest today |
| `macos-x86_64` | yes | true | shipped inside the 1.0.103 universal DMG; its Python digest is empty until somebody fetches and pins that asset |
| `windows-x86_64` | yes | true | built by `.github/workflows/build-windows.yml`, which fails instead of skipping when resources are unpinned |
| `linux-x86_64` | yes | false | compiles in the `linux-compiles` CI job; **not** a release target |
| `linux-aarch64` | yes | false | same, and it needs the arm64 host packages |
| `windows-aarch64` | yes | false | an x86_64 build runs on ARM64 Windows through emulation |
| `harmonyos-arm64` | yes | false | `kind = "sidecar"`: no Tauri bundle and no build implementation (`build/harmonyos.md`) |

Declaring a target prepares the layout; it is **not** a support claim. Change a
row only after a real build and smoke test.

---

## 5. Adding a platform

1. `build/targets.toml` - add a `[[target]]` block with `kind`,
   `verified`, `triple`, `runtime_dir`, `tauri_os`, `runtime_profile`.
2. **Nothing in the scripts.** `build.sh` / `build.ps1` read the triple and
   the runtime directory from that block. The `case` / `switch` left in each
   script only covers pre-1.1.3 trees and warns when it is used.
3. `close-app/resources/platforms/<runtime_dir>/README.md` - document the payload.
4. `build/runtime-manifest.toml` - add the runtime entries for the new target,
   then regenerate the lock: `python3 scripts/generate-runtime-lock.py`.
5. `close-app/tauri.<os>.conf.json` - only if the bundle format differs.
6. Add this file's table row, and mark it honestly.

Do **not** fork the source archive.

