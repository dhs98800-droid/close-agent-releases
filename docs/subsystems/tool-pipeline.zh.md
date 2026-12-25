# 工具管线

每个工具只注册一次，并通过同一个共享工具面暴露给 GUI 运行时、CLI、`close ask`
与 TUI。

## 注册表

- `close-core/src/tool.rs` 定义 `Tool` trait 与 `ToolRegistry`。
- `close-core/src/tools/mod.rs` 拥有 `BUILTIN_TOOL_NAMES`、
  `MODEL_EXPOSED_TOOLS`、`TOOL_ALIASES` 与 `ALIAS_RETIRED`。每个工具在
  `close-core/src/tools/` 下一个文件。
- 注册名共 84 个（含能力门控的 read_media）；模型只看到暴露子集，退役名字仍按自己的实现执行。
  `AGENT_ATLAS.md` 写明这些数字，`close-core/tests/tool_surface_audit.rs`
  与源码表对账。
- `close-gui/src/tool_surface.rs` 把内置工具与 `recall`、Close ops、MCP 工具、
  WASM 插件工具和后台任务工具合并。`close-cli/src/shared.rs` 与
  `close tools` 读取同一工具面，由 `close-cli/tests/g07_tool_surface_parity.rs`
  钉住。

## 执行顺序

1. 解析并校验参数；空参数调用必须返回可操作的错误
   （`tool_surface_audit.rs` 逐个检查工具）。
2. `safety.rs` 做风险分级；高风险调用在 `approval.rs` 中等待审批，超时走
   `fallback.rs`。
3. 经过能力策略与沙箱（`sandbox.rs`）、工具并发上限（`tool_gate.rs`）以及
   单次调用超时（`tool_timeout.rs`）。
4. 文件写入与删除在触碰磁盘前先由 `journal.rs` 记账。
5. 大输出在唯一决策点 `output_truncate.rs` 截断。

## 工具文案

前端为一次调用打印的句子来自唯一表 `close-core/data/tool-text.json`，生成到
`close-gui/web/tool_text.js`，CLI 通过 `tool_text.rs` 与
`close-cli/src/tool_row.rs` 读取。该表包含完整的 `zh` 与 `en` 两列；非中文
终端语言使用 `en` 表，避免工具行回退成中文。`gen_tool_text.rs` 重新生成 JS
模块，漂移会导致测试失败。

## 新增工具

新增模块、注册名字、决定可见性、在能力表中加一行、写契约测试，并运行
`python3 scripts/map-check.py .`。不要手改生成的工具文档。
