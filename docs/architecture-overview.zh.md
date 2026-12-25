# 架构

Close Agent 是一个本地进程树，由多个小型 Rust crate 与无需构建的 Web 客户端
组成。同一套内核同时服务桌面窗口、浏览器 UI、终端 TUI 与 `close` CLI。本页
是地图；逐模块细节见 `AGENT_ATLAS.md` 与 `docs/subsystems/`。

## 分层

| 层 | Crate / 路径 | 职责 |
|---|---|---|
| L0 内核 | `close-core/src/` | ReAct 循环、工具、模型接入、提示词、上下文预算、安全、记账、沙箱策略 |
| L1 微内核 | `close-microkernel/src/` | 任务、能力、IPC、调度、系统调用、平台 trait |
| 插件宿主 | `close-plugins/src/`、`close-abi/src/` | wasmtime 宿主、能力闸控主机函数、ed25519 签名、ABI v1 |
| 运行时 | `close-runtime/src/` | 把微内核与插件管理器装配为一个运行时 |
| 线协议 | `close-app-server/src/` | 与任何前端共享的、传输无关的消息 |
| 本地服务 | `close-gui/src/` | axum HTTP/SSE 服务、SQLite + FTS5 存储、agent worker 线程、内嵌 Web UI |
| 前端 | `close-gui/web/`、`close-cli/src/`、`close-app/src/` | Web UI、`close` CLI + TUI、Tauri 桌面壳 |
| 集成 | `close-mcp/src/`、`close-lsp/src/` | MCP 客户端/服务端与 LSP 客户端 |

依赖方向是单向的：`close-app-server` 既不依赖内核也不依赖 GUI；`close-gui`
通过 `close-gui/src/tool_surface.rs` 中的共享工具面依赖 `close-core`。

## 请求流

```text
GUI / TUI / CLI
      |  HTTP / SSE or in-process command
      v
close-gui::state  --command-->  close-gui::runtime  -->  close-core::agent
      ^                                                        |
      |  AgentEvent (SSE broadcast)                            | tool calls
      +--------------------------------------------------------+
                                                               v
                                       journal -> sandbox policy -> tools -> provider
```

1. 前端发送任务（`POST /api/chat` 或 app-server 上的一条命令）。
2. `close-gui/src/runtime.rs` 在 worker 线程上运行 agent 回合，
   `close-core/src/agent/` 驱动 ReAct 循环。
3. 每次写入都由 `close-core/src/journal/` 预先备份；删除的文件移入数据目录下的
   回收站。
4. 工具调用由 `close-core/src/safety/` 分级，并由 `approval.rs` / `sandbox.rs`
   把关。默认构建在三平台都编译内核沙箱后端链（Seatbelt / bwrap→Landlock /
   Windows ACL，探测失败 fail-closed）；`platform-native` 只用于可选 PTY 特性。
5. 事件以 `AgentEvent` 返回，写入 SQLite，并通过 SSE 广播给前端。

## 存储与状态

- `close-gui/src/db.rs` 拥有 SQLite + FTS5（会话、消息、计划、用量）。
- `close-core/src/paths.rs` 是配置、数据、记账、回收站与数据库位置的唯一决策点；
  测试通过 `CLOSE_CODE_HOME` 与 `CLOSE_CODE_DATA_DIR` 移动它们。
- `close-core/src/config/` 维护分层配置与热重载；模型 Key 通过
  `close-core/src/secrets.rs` 存入操作系统钥匙串，不写入 `config.toml`。

## 前端结构

`close-gui/web/` 是纯 HTML/CSS/JS，无构建步骤、无 npm。客户端由固定顺序加载的
五个切片组成（`app-core.js`、`app-chat.js`、`app-tools.js`、`app-sessions.js`、
`app-shell.js`），每片上限 4000 行，另有若干小功能模块。每个浏览器资产都在
`close-gui/src/server.rs` 的 `EMBEDDED_ASSETS` 中登记，并由
`close-gui/tests/v105_static_assets.rs` 请求验证。

界面文案表位于 `close-gui/web/i18n-core.js`（en 与 zh 完整）以及九门语言叠加文件；
详见 `docs/subsystems/gui.md`。

## 测试与门禁

测试套件就是契约：`cargo test --workspace` 加上 `scripts/` 中的静态门禁（地图、
文档断言、双语文档、品牌、local-only 审计、平台审计、workflow 审计、运行时锁、
源码包验收）。命令见 `docs/testing.md`，哪条测试钉住什么行为见
`AGENT_ATLAS.md`。
