# close-runtime -- Startup assembly (owns "wiring the kernel and services together")

`bootstrap.rs` builds the microkernel from `BootstrapConfig` -> loads plugins -> produces the `Runtime` health state;
`runtime.rs` holds the `Runtime` (kernel + `PluginManager` + startup duration).

> Parent guide: `../AGENT_ATLAS.md`

- Currently a minimal scaffold; the desktop app actually starts through `close-gui`'s `boot.rs`.
- Before changing anything here, check whether callers in `close-gui` / `close-cli` are affected.

```bash
cargo test -p close-runtime
```
