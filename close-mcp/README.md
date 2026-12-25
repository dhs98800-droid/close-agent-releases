# close-mcp — MCP 協定（專管「接外部 MCP 伺服器」）

MCP client（stdio 與 SSE 兩種傳輸）+ 獨立 server（`src/bin/`），讓外部 MCP 工具
以 `mcp__<server>__<tool>` 之名出現在工具列。

> 上層導覽：`../AGENT_ATLAS.md`

- `src/`：client 實作（連線、握手、工具列舉、呼叫、逾時與錯誤映射）與 server 端
- `src/bin/`：`close-mcp` 執行檔（被 `close-app/resources/cli/` 收錄）
- `tests/`：協定層測試

注意：工具名格式 `mcp__<server>__<tool>` 是對外契約，不可改；未連上時工具不應出現在清單中。

```bash
cargo test -p close-mcp
```
