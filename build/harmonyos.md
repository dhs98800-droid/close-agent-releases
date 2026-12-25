# HarmonyOS NEXT — what fits, what does not, and the fill-in points

Status: **P0 (declared slot + documentation) only.** Nothing here is built by
`build.sh`, and this document deliberately promises no code. Read §5 before you
plan work against it.

---

## 1. Why this is not a `cargo tauri build` target

HarmonyOS NEXT applications are `.hap` packages: an ArkTS/ArkUI project compiled
by DevEco Studio's Hvigor toolchain, signed with a Huawei-issued profile, and
installed by the system installer. Tauri has no HarmonyOS backend, and a `.hap`
is not something a Rust bundler emits.

So `harmonyos-arm64` in `build/targets.toml` is declared as:

```toml
kind = "sidecar"     # not a Tauri target
tauri_os = "none"    # no tauri.<os>.conf.json is merged
bundle_output = "hap"
triple = "aarch64-unknown-linux-ohos"
runtime_profile = "none"
```

The slot exists so the triple, the payload directory, the manifest entries and
the lock are honest and testable. It does **not** mean a .hap comes out of this
repository.

A second constraint shapes everything below: **a normal HarmonyOS NEXT app cannot
`execve` an ELF binary bundled inside its `.hap`.** There is no supported
"spawn a sidecar process" path for third-party apps distributed through
AppGallery. Spawning works only for system applications or over `hdc` during
debugging, which is not a shipping form.

---

## 2. The shape that does work: CLI + local service + Web UI, in one process

The architecture stays the one the product already has — a local HTTP service and
a Web UI — but the Rust part is loaded **in-process**, not started as a child:

```
┌──────────────────────────── .hap (ArkTS, DevEco) ─────────────────────────────┐
│  entry/src/main/ets/  ArkTS shell                                             │
│    ├── UIAbility          window + lifecycle                                 │
│    ├── Web component      loads the same close-gui/web assets over            │
│    │                      http://127.0.0.1:<port>                             │
│    └── NAPI binding       requireNativeModule('close_core')                   │
│                                     │                                         │
│  libs/arm64-v8a/libclose_core.so    ▼                                         │
│    close-core + close-gui server, compiled as a cdylib with napi-rs:          │
│    axum/HTTP listener on 127.0.0.1, tool loop, workspace, sandbox policy       │
└───────────────────────────────────────────────────────────────────────────────┘
```

* The Web UI is the same `close-gui/web` directory; only its transport origin
  differs.
* The port is bound to loopback inside the app's own process; `CLOSE_GUI_PORT`
  keeps working as an override.
* Anything that needs a *child process* (shell tools, external binaries) has no
  OS-level answer on this platform — see §4.

**P1 (not this round)** is exactly this cdylib + napi-rs + ArkTS shell work. It is
a separate project: it adds a build target that produces a `.so`, a DevEco module,
and a NAPI surface. Do not start it by adding `napi` to the workspace manifest —
that would put a platform SDK into the dependency graph of every desktop build.

---

## 3. Tier 3: nightly + `-Z build-std`, and CI must not try on stable

`aarch64-unknown-linux-ohos` is a **Tier 3** rustc target. There is no precompiled
`std` for it in stable or nightly, so:

```bash
rustup target add aarch64-unknown-linux-ohos        # fails: no std component
cargo build --target aarch64-unknown-linux-ohos     # fails: can't find crate for `std`
```

The only supported invocation:

```bash
rustup component add rust-src --toolchain nightly
cargo +nightly build --target aarch64-unknown-linux-ohos \
      -Z build-std=std,panic_abort
```

plus the OpenHarmony NDK's clang as the linker:

```bash
export OHOS_NDK=/path/to/ohos-sdk/native
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER="$OHOS_NDK/llvm/bin/clang"
export CC_aarch64_unknown_linux_ohos="$OHOS_NDK/llvm/bin/clang"
```

CI rule: never put this target in the normal matrix, never run it on stable, and
never treat "can't find crate for `std`" as a source regression. `build.sh`
refuses the target (exit 3) and prints this command; it also skips
`rustup target add` for it, because that failure is noise, not information.

---

## 4. Sandbox on a platform with no kernel confinement

The Rust sandbox has two layers, and only one of them needs the OS:

| Layer | What it is | On HarmonyOS NEXT |
|---|---|---|
| policy | `path_policy` + `Policy::check_write` + tool allowlist — plain path comparison inside our own process | **works unchanged**, it never asks the OS |
| capability | the macOS `sandbox-exec`/Seatbelt arm that confines child processes in the kernel | **does not exist**; a .hap cannot spawn the processes it would confine |

Consequences, which the implementation must state rather than paper over:

1. `enforces()` cannot stay a `bool`. It becomes three-valued —
   `Kernel` (macOS today), `PolicyOnly` (this platform), `Off` (`danger`).
   The settings panel must say "policy-enforced (no kernel confinement)" instead
   of claiming a sandbox it cannot provide.
2. Subprocess tools (`run_shell` and anything that starts a binary) are
   **unavailable** on this target: compiled out or failing closed with a clear
   reason. A tool that silently degrades is worse than a tool that refuses.
3. Read-only / workspace tiers keep their meaning for every in-process operation
   (file writes, workspace confinement, path resolution). That is the part that
   does not depend on system capability, and it is the part worth keeping.

---

## 5. Fill-in points (the complete list)

Nothing below can ship in a neutral source ZIP; that is why they are FILL-ME or
environment-driven. `build.sh --check --target harmonyos-arm64` reports the state
of the first row and stops there.

| # | What | Where it goes | Notes |
|---|---|---|---|
| 1 | CPython for `aarch64-unknown-linux-ohos` | `build/runtime-manifest.toml`, entry `python` / target `harmonyos-arm64`, `required = false` | No upstream artifact exists (python-build-standalone has no ohos target). Cross-compiling CPython with the NDK is a P2 task. The Rust core does not need it; the settings panel must show Python features as off. |
| 2 | Signing material | **never in the ZIP** — `HARMONY_SIGN_P12`, `HARMONY_SIGN_CER`, `HARMONY_SIGN_P7B`, `HARMONY_SIGN_ALIAS`, `HARMONY_SIGN_PASSWORD` | `.p12` / `.cer` / `.p7b` come from AppGallery Connect and DevEco. `scripts/build-harmony.sh` does **not exist** (nothing in this tree builds a .hap). When it is written it must refuse to run when any of these is missing, and must never write them to disk. |
| 3 | DevEco shell project | `harmony/` (new, P1): `AppScope/`, `entry/src/main/module.json5`, `build-profile.json5`, `hvigorfile.ts`, `oh-package.json5` | Also declares the permissions the app asks for (`ohos.permission.INTERNET` for the loopback listener, file access for the workspace). |
| 4 | Web assets | `close-gui/web` copied into `entry/src/main/resources/rawfile/web/` at build time | The same files the desktop build serves; no fork, no second UI. |
| 5 | Rust artifact | `libclose_core.so` for `arm64-v8a` in `entry/libs/arm64-v8a/` | Built by P1. Until then this slot produces nothing. |

---

## 6. What P0 actually changed

* `build/targets.toml`: the `harmonyos-arm64` slot with `kind`, `triple`,
  `runtime_profile = "none"`; the Tier 3 warning is a comment at the top of the
  file, next to the other build-gate notes.
* `build/runtime-manifest.toml`: python (optional), close-cli, close-mcp
  entries, each explaining why it is optional or what form it takes.
* `build/runtime-lock/harmonyos-arm64.json`: generated, not hand-written.
* `close-app/resources/platforms/harmonyos-arm64/README.md`: payload rules and
  the two facts that cost a week if learned late.
* `build.sh` / `build.ps1`: a sidecar target is rejected with a pointer here
  instead of producing a confusing triple error.

Not in P0: any build for this target, any napi-rs dependency, any DevEco project,
any signing automation.
