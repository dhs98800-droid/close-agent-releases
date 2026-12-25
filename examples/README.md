# examples/ — 範例

> 上層導覽：`../AGENT_ATLAS.md`

## `hello_plugin/`

最小可用的 WASM 插件範例（workspace 成員，會被 `cargo build --workspace` 一起建）。
用來對照 `../close-abi/` 的 ABI v1 契約與 `../close-plugins/` 的宿主載入流程。

```bash
cargo build -p hello_plugin --target wasm32-unknown-unknown
```
