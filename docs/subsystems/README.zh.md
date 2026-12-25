# 子系统

本目录每页描述一个子系统，面向需要改动它的贡献者：入口、不变量、测试与失败
模式。模块索引在 `AGENT_ATLAS.md`；分层总览在 `docs/architecture-overview.md`。

| 子系统 | 文档 | 主要文件 |
|---|---|---|
| 微内核与能力 | `docs/subsystems/microkernel.md` | `close-microkernel/src/` |
| WASM 插件与签名 | `docs/subsystems/plugins.md` | `close-plugins/src/`、`close-abi/src/`、`close-runtime/src/` |
| Agent 循环与回合终态 | `docs/subsystems/agent-loop.md` | `close-core/src/agent/`、`turn_outcome.rs`、`plan_ledger.rs` |
| 工具管线 | `docs/subsystems/tool-pipeline.md` | `close-core/src/tool.rs`、`tools/`、`close-gui/src/tool_surface.rs` |
| 模型接入 | `docs/subsystems/providers.md` | `close-core/src/providers/`、`openai_provider.rs`、`thinking.rs` |
| 会话持久化 | `docs/subsystems/session-persistence.md` | `close-gui/src/db.rs`、`close-core/src/journal/` |
| 沙箱与审批 | `docs/subsystems/sandbox.md` | `close-core/src/sandbox/`、`approval.rs`、`safety.rs` |
| App Server 协议 | `docs/subsystems/app-server.md` | `close-app-server/src/` |
| MCP 与 LSP | `docs/subsystems/mcp-lsp.md` | `close-mcp/src/`、`close-lsp/src/` |
| Web GUI 与国际化 | `docs/subsystems/gui.md` | `close-gui/src/server.rs`、`close-gui/web/` |
| 终端界面与 CLI | `docs/subsystems/cli-tui.md` | `close-cli/src/` |
| Close (Beta) 编排 | `docs/subsystems/close-mode.md` | `close-gui/src/close_ops.rs`、`items.rs` |
| 记忆与上下文预算 | `docs/subsystems/memory-context.md` | `close-core/src/context_budget.rs`、`compact_policy.rs`、`memory_store.rs` |
| 技能、Hooks 与自进化 | `docs/subsystems/skills-hooks.md` | `close-core/src/skill.rs`、`hooks.rs`、`compiler.rs` |

## 如何阅读子系统页

每页结构相同：职责、数据流、契约与门禁、扩展点。文件路径是权威；若页面与代码
不一致，修页面。
