# close-runtime — 啟動裝配（專管「把內核與服務組起來」）

`bootstrap.rs` 依 `BootstrapConfig` 建立微內核 → 載入插件 → 產生 `Runtime` 健康狀態；
`runtime.rs` 持有 `Runtime`（內核 + `PluginManager` + 啟動耗時）。

> 上層導覽：`../AGENT_ATLAS.md`

- 目前為最小可用骨架（scaffold），桌面應用實際啟動走 `close-gui` 的 `boot.rs`。
- 改這裡前先確認 `close-gui` / `close-cli` 兩邊的呼叫端是否受影響。

```bash
cargo test -p close-runtime
```
