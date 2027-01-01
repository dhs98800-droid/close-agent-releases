# examples/ - examples

> One level up: `../AGENT_ATLAS.md`

## `hello_plugin/`

The smallest usable WASM plugin example (a workspace member, so `cargo build
--workspace` builds it too).
Use it to compare the ABI v1 contract in `../close-abi/` with the host loading
flow in `../close-plugins/`.

```bash
cargo build -p hello_plugin --target wasm32-unknown-unknown
```
