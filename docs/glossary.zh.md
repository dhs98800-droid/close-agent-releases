# 术语表

Close Agent 的代码、测试与文档中使用的术语。

| 术语 | 含义 |
|---|---|
| 回合（Turn） | 一次用户请求及回答它的 agent 循环，以终态结束。 |
| ReAct 循环 | `close-core/src/agent/` 中的 请求 → 模型 → 工具调用 → 观察 循环。 |
| 记账（Journal） | `close-core/src/journal/` 中的写前快照存储；每次写入落盘前都被记录。 |
| 回收站（Trash） | 数据目录下可恢复的删除位置（`<data>/close_trash/<task>/`）。 |
| 工具面（Tool surface） | 暴露给模型与所有前端的唯一工具注册表（`close-gui/src/tool_surface.rs`）。 |
| 核心切片（Core slice） | 每门语言都必须翻译的 UI i18n 键集合；在 `close-gui/i18n.manifest.json` 中声明。 |
| 语言叠加文件 | 扩展基础 en/zh 文案表的 `close-gui/web/i18n-<code>.js` 文件。 |
| App Server | `close-app-server` 中内核与前端共享的传输无关消息协议。 |
| MCP | Model Context Protocol；Close 同时充当客户端与服务端（`close-mcp`）。 |
| LSP | `close-lsp` 中的 Language Server Protocol 客户端；符号查询可回退到文本搜索。 |
| WASM 插件 | 遵循 `close-abi` v1、受能力位闸控的 wasmtime 模块。 |
| 微内核 | `close-microkernel` 中的 L1 层：任务、能力、IPC、调度、系统调用。 |
| Atelier | 正式的本地自治与编排模式：契约、哈希链账本、可执行验收与 GUI 任务工作区（`close-core/src/atelier.rs`、`close-cli/src/super_agent.rs`、`close-gui/web/close-missions.js`）。旧 Close 对话模式已在 GUI 中禁用；`close-gui/src/close_ops.rs` 与 `items.rs` 仅保留为兼容数据层。 |
| 计划账本 | `close-core/src/plan_ledger/` 中有证据支撑的清单；完成状态必须挣得。 |
| 策略账本 | 连续失败后确定性地换路（`close-core/src/strategy.rs`）。 |
| 审批回落表 | 判定器超时时使用的确定性决策表（`close-core/src/fallback.rs`）。 |
| 红色探针 | 针对旧树运行测试，证明回归测试在修复前是红的。 |
| 配对记录 | 保存双语文档逐节哈希的 `.i18n.yaml` 文件。 |
