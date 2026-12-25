# MCP 与 LSP 集成

Close 既是 MCP 客户端也是 MCP 服务端，并用 LSP 做符号查询，失败时回退到文本
搜索。

## MCP

- `close-mcp/src/client.rs` 连接已配置的 stdio/SSE MCP 服务；它们的工具以
  `mcp__<server>__<tool>` 出现在共享工具面上（命名空间逻辑在
  `namespace.rs`）。
- `close-mcp/src/server.rs` 把 Close 自己的工具暴露给外部 agent；
  `close mcp serve` 启动它。
- `jsonrpc.rs`、`session.rs`、`protocol.rs` 与 `transport/` 实现 JSON-RPC
  分帧、会话与传输。
- `close mcp list` 列出已配置的服务。

## LSP

- `close-lsp/src/lib.rs` 实现客户端。符号查询优先走 LSP，单次查询超时 5 秒；
  服务端过慢或不可用时回退到文本搜索。`CLOSE_LSP=0` 完全关闭 LSP。
- `close-core/src/tools/grep_files.rs` 中的 `find_symbol` 与 `find_references`
  是工具层入口。

## 测试

- `close-mcp` 测试覆盖协议分帧、命名空间转义、会话生命周期与服务端工具面；
  mock 二进制位于 `src/bin/`。
- `close-lsp` 测试覆盖回退计时与响应解析；
  `close-core/tests/lsp_consistency.rs` 检查与文本回退的一致性，
  `close-core/tests/v221_mcp_tools.rs` 通过内核验证 MCP 工具。
