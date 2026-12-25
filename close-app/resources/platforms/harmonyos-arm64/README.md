# HarmonyOS NEXT arm64 payload directory

**This is not a desktop payload directory.** `harmonyos-arm64` has
`kind = "sidecar"` in `build/targets.toml`: there is no `cargo tauri build` and no
Tauri bundle. The `.hap` is produced by DevEco Studio / Hvigor from an ArkTS
project, and its signing material can never live in a neutral source ZIP.

What may legitimately be staged here:

```
platforms/harmonyos-arm64/
├── python/            OPTIONAL, a CPython cross-compiled for
│                      aarch64-unknown-linux-ohos (does not exist upstream)
└── cli/               filled by the build, not by hand
```

Read `build/harmonyos.md` before changing anything here. Two facts that cost a
week if you learn them the hard way:

1. `aarch64-unknown-linux-ohos` is a **Tier 3** rustc target: no precompiled
   `std` exists, so it needs nightly + `-Z build-std`. A stable attempt fails
   with "can't find crate for `std`", which looks like a source bug.
2. A normal HarmonyOS NEXT app cannot `execve` an ELF bundled inside its
   `.hap`. The Rust side must be loaded **in-process** (cdylib via NAPI), not
   spawned as a sidecar executable.
