# Linux arm64 runtime resources

Put the **Linux arm64** runtime dependencies for this target here:

```
platforms/linux-aarch64/
├── python/            relocatable CPython (aarch64), `bin/python3` at the top level
└── cli/               `close` and `close-mcp` (filled by build.sh)
```

`build.sh --check --target linux-aarch64` lists exactly what is missing.

Host packages are **not** staged here — install them on the build machine:

```
libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev \
libsoup-3.0-dev build-essential pkg-config
```

On Debian/Ubuntu arm64 these resolve to the arm64 flavour on an arm64 host. A
cross build from x86_64 does **not** work here: the WebKitGTK sysroot is host
architecture, and Tauri has no supported cross path for a Linux bundle. Use a
native arm64 machine or a multi-arch container (`docker run --platform linux/arm64`).

The Python payload must match: `file python/bin/python3` has to say aarch64.
An x86_64 payload builds fine and fails at runtime with "Exec format error".
