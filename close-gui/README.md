# close-gui — 本地服務與會話層（專管「聊天怎麼跑起來、怎麼存」）

**職責**：起一個 axum 本地 HTTP 服務（`127.0.0.1:<隨機埠>`，帶每進程隨機 API
token），用 SSE 串流給前端；在**獨立執行緒 + 獨立 tokio runtime** 跑 agent worker；
用 SQLite(FTS5) 存會話與訊息；負責匯出。

> 上層導覽：`../AGENT_ATLAS.md`　前端在 `web/`（見 `web/README.md`）

## 關鍵檔案

| 檔案 | 內容 |
|---|---|
| `src/boot.rs` | `start_server()`：起 axum、`spawn_runtime()` 起 agent worker 執行緒 |
| `src/runtime.rs` | worker 迴圈：`build_tools()` / `build_providers()`、`AgentCommand`（`Cancel` / `CancelSession`） |
| `src/server.rs` | 路由與 `/api/*` 認權（`Authorization` token）、靜態資源免驗 |
| `src/events.rs` | SSE 事件推送（token 串流、工具呼叫、思考區塊） |
| `src/db.rs` | SQLite + FTS5 schema 與遷移（含 `messages.reasoning` 欄位） |
| `src/dto.rs` / `src/state.rs` | 請求/回應型別、共享狀態 |
| `src/export.rs` | 會話匯出 |
| `src/workspace.rs` | 內嵌工作空間的**第二監聽口**（獨立 token）：檔案/樹/終端/工具橋 |
| `src/jobs.rs` / `src/quota.rs` / `src/logging.rs` | 後台任務、資料目錄預算、檔案日誌 |
| `src/failure.rs` / `src/outcome_history.rs` | 一次失敗只有一個出口、終態屬於 transcript |
| `src/items.rs` / `src/close_ops.rs` | Close (Beta) 的 items 與本地編排 |
| `web/` | 內嵌前端（編譯進二進位，改前端必須重編 Rust） |

完整模組清單與職責見 `../AGENT_ATLAS.md` §6.1。

## 常見注意點（歷史缺陷）

- worker 執行緒在 `build_tools()` / `build_providers()` 裡 panic → worker 死掉 →
  之後每個 `/api/chat` 都回 `500 worker_down / runtime worker unavailable`。
- 頂層 agent 只看自己的 `cancel_flag`；子 agent 才看進程級登記表——改取消語意前
  先看 `close-core/src/agent/` 的 `cancel_effective` 註解。
- 前端資產是編進二進位的，不存在「只換 JS 不重編」的路徑。

## 驗證

```bash
cargo test -p close-gui
```
