# close-microkernel — L1 微內核（專管「IPC、能力、排程、syscall」）

只做機制、不做業務：路由訊息、管能力表、排程任務。業務邏輯在 `close-core` 與插件。

> 上層導覽：`../AGENT_ATLAS.md`

## 子模組

| 目錄 | 內容 |
|---|---|
| `src/ipc/` | `Chan`（MPSC SegQueue，零拷貝 `Message`）、`IpcRouter`（`ChanId → Arc<Chan>`）、CAS `pending` 計數防 check-then-push 競態 |
| `src/capability/` | `CapRights` 位圖、`CapTable`、`downgrade()` 不可提權、`delegate()` 降權轉移 |
| `src/scheduler/` | 5 條優先佇列 + worker 執行緒；Ready → Running → Exited |
| `src/syscall/` | 12 個 syscall：cap create/destroy/delegate、chan create/send/recv、task spawn/exit、mem map/unmap、time、log |
| `src/platform/` | `Platform` trait：fs / process / network / time / crypto / random（child handle 追蹤使 kill/wait 不再是空操作、DNS 用真解析） |
| `benches/` | 效能基準 |
| `src/service.rs` | 型別化服務註冊表（`ServiceKey<T>`、provider、generation、可替換/移除） |
| `src/events.rs` | 型別事件匯流排（emit / bail / serial / waterfall、可釋放訂閱） |
| `src/effect.rs` | 可逆 effect scope（LIFO 卸載、單一 effect 提前釋放、panic 隔離） |
| `src/plugin.rs` | 插件生命週期宿主（Pending/Loading/Active/Failed/Unmounting、依賴序、替換重載、失敗回滾、快照/歷史） |
| `src/contracts.rs` | 六個可替換服務契約：provider / tools / sandbox / mcp / storage / approval（另含 plugins 清單） |

服務層對照 reference 的 Cordis（`vendor/cordis/src/fiber.ts`、`events.ts`、`service.ts`、
`registry.ts`）：每個插件是一個 effect scope，`provide` / `on_*` 都在卸載時按
LIFO 自動撤銷；替換一個服務會讓所有 active consumer 重新載入；`mount_all` 先做
依賴拓撲排序並在失敗時回滾已掛載的插件。

## 注意

- L1 / L2 邊界刻意保留，未來可搬到進程邊界而不破壞建置。
- 能力模型目前由 `close-plugins` 在執行時消費；其他 crate 仍在同進程。

```bash
cargo test -p close-microkernel
```
