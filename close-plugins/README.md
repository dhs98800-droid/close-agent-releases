# close-plugins -- WASM plugin host (owns "third-party extensions")

Uses wasmtime to load `.wasm` files under `~/.close-code/plugins/` (a sibling `<id>.json` sidecar with the same id provides
`description` / `schema`), executes them with a real `Linker` / `Instance` / `call`, and registers tools as
`plugin__<id>`.

> Parent guide: `../AGENT_ATLAS.md`

## Highlights

- 5 **capability-gated** host functions: `host_log`, `host_read_file`, `host_write_file`,
  `host_call_llm`, `host_register_tool` -- availability is decided by the
  `CapRights` bitmap in `close-microkernel` (the capability model is enforced at runtime).
- Plugins require signature verification; for the ABI contract see `../close-abi/` and the ADR alongside `../docs/adr/ADR-0001-undo-coverage.md`.
- CLI entry: `close plugin add|list|remove|info` (implemented in `close-cli`).

## Verify

```bash
cargo test -p close-plugins
```
