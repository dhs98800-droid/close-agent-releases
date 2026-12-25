# close-lsp — LSP 客戶端（專管「符號查找」）

為 `find_symbol` / `find_references` 提供 LSP 後端：先走真正的語言伺服器，
5 秒內沒結果就回退到文字搜尋（`close-core` 的 `grep_files` 詞邊界比對）。

> 上層導覽：`../AGENT_ATLAS.md`

- `src/`：LSP 連線、文件同步（同一檔案只 `didOpen` 一次，之後 `didChange` 帶遞增版本）、
  位置解析，以及連線結束時的 `shutdown` / `exit` 收尾（有上限，不會卡住 `Drop`）
- `src/bin/close-lsp-mock.rs`：測試用的假語言伺服器（bin 名 `close-lsp-mock`），
  由 `tests/` 以 `CLOSE_LSP_CMD` 指向；`lsp_bridge` 工具本身在 `close-plugins`，
  直接呼叫本 crate 的 `find_symbol` / `find_references`，不經過這個 bin
- `tests/`：`lsp_e2e.rs`（假伺服器跑通 `workspace/symbol` + references）、
  `doc_sync.rs`（`didOpen` / `didChange`）、`graceful_shutdown.rs`、`reader_stop.rs`

注意：回退路徑必須維持「詞邊界匹配」，否則 `find_symbol` 會誤命中子字串。

LSP 與純文字兩條路徑的對照測試在 `close-core/tests/lsp_consistency.rs`（跨 crate，
不在本目錄的 `tests/`）。

```bash
cargo test -p close-lsp
```
