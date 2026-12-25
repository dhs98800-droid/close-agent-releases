# Linux x86_64 runtime resources

Put the **Linux 64-bit** runtime dependencies for this target here:

```
platforms/linux-x86_64/
├── python/            relocatable CPython, `bin/python3` at the top level
└── cli/               `close` and `close-mcp` (filled by build.sh)

There is no `ollama/` directory: the app stopped shipping an inference engine in
1.0.120 (`close-gui/src/boot.rs:363-365`), and `build/runtime-manifest.toml` has no
entry with `dest = "ollama"`.
```

`build.sh --check` lists exactly what is missing. Host packages (WebKitGTK,
libsoup-3, librsvg) are NOT staged here — install them with your distro's
package manager; see BUILD.md.
