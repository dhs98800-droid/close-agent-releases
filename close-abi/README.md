# close-abi — WASM 插件 ABI v1（專管「插件與宿主的介面契約」）

版本化的 export/import 契約 + semver 相容判定。改這裡等於改對外 ABI，所有既有插件
都受影響。

> 上層導覽：`../AGENT_ATLAS.md`

- 只放契約型別與版本常數，不含執行邏輯；宿主實作在 `../close-plugins/`。
- 破壞性變更必須升 ABI 主版本並保留舊版相容路徑。
- 範例插件：`../examples/hello_plugin/`
