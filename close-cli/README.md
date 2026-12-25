# close-cli — `close` 命令列（專管「終端機介面」）

`close` 執行檔：無 GUI 也能跑 agent、列工具、管 MCP 與插件、匯出會話。另有內建 TUI。

> 上層導覽：`../AGENT_ATLAS.md`

## 子命令（`src/main.rs`）

| 命令 | 作用 |
|---|---|
| `close ask` | 對 agent 下一個任務，串流輸出 |
| `close tools` | 列出已註冊工具（來自註冊表，別手改清單） |
| `close mcp` | MCP 相關（含 `mcp serve`，轉呼叫 `close-mcp`） |
| `close plugin` | `add` / `list` / `remove` / `info` WASM 插件 |
| `close export` | 匯出會話 |
| `close --version` | 版本字串由 workspace `Cargo.toml` 派生（不要在文件裡寫死號碼） |

## 檔案

- `src/main.rs`：clap 子命令定義與分派
- `src/lib.rs`：可被 GUI/測試重用的邏輯
- `src/tui/`：`app.rs`（狀態機）、`render.rs`（畫面）、`store.rs`（會話儲存）、
  `undo.rs`（回滾互動）、`refs.rs`（引用解析）、`panels.rs`（面板）
- `src/app_client.rs`（呼叫本地服務）、`src/tool_row.rs`（工具列渲染）、`src/style.rs`（配色）

## 建置與驗證

```bash
cargo build --release -p close-cli
cargo test -p close-cli
./target/release/close --version
```
