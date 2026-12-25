# close-plugins — WASM 插件宿主（專管「第三方擴充能力」）

用 wasmtime 載入 `~/.close-code/plugins/` 下的 `.wasm`（同 id 的 `<id>.json` 側檔提供
`description` / `schema`），以真實 `Linker` / `Instance` / `call` 執行，工具註冊為
`plugin__<id>`。

> 上層導覽：`../AGENT_ATLAS.md`

## 要點

- 5 個**能力閘控**的 host function：`host_log`、`host_read_file`、`host_write_file`、
  `host_call_llm`、`host_register_tool`——是否可用由 `close-microkernel` 的
  `CapRights` 位圖決定（能力模型在執行時真正生效）。
- 插件需簽名驗證；ABI 契約見 `../close-abi/` 與 `../docs/adr/ADR-0001-undo-coverage.md` 同層的 ADR。
- CLI 入口：`close plugin add|list|remove|info`（實作在 `close-cli`）。

## 驗證

```bash
cargo test -p close-plugins
```
