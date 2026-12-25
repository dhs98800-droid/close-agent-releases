# 终端界面与 CLI

`close-cli` 提供 `close` 命令与三栏终端 TUI。两者与 GUI 共享工具面和持久化层。

## CLI 面

`close-cli/src/main.rs` 定义 clap 命令表：44 个可见顶层命令（另有 5 个隐藏
维护入口：`profile`、`office`、`hooks`、`im`、`subagents`）。可见集合为
`app`、`self-test`、`ask`、`tools`、`eval`、`fix`、`sandbox`、`services`、
`permission`、`trust`、`map`、`evolve`、`providers`、`models`、`usage`、
`mcp`、`plugin`、`export`、`session`、`memory`、`settings`、`plan`、`jobs`、
`undo`、`changes`、`files`、`attach`、`advisor`、`skill`、`tasks`、
`allowlist`、`update`、`item`、`close`、`schedule`、`goal`、`team`、
`workflow`、`webhook`、`serve`、`sdk`、`acp`、`web`、`auth`。完整参考：
`docs/cli/reference.md`。

在终端中直接运行 `close` 会打开 TUI；没有 TTY 时裸 `close` 会在 stderr 打印
三行拒绝提示并以 2 退出。`close-cli/src/app_client.rs` 与运行中的 app-server
协议通信；`close serve` 是本地 TCP 守护进程（协议 1.2）；
`close-cli/src/shared.rs` 构建共享工具面；`close-cli/src/tool_row.rs` 渲染与
GUI 相同的工具行。

## TUI

- `tui/app.rs` 是状态机与事件循环。
- `tui/render.rs` 绘制 transcript、计划条、待办面板、自动化面板与浮层。
- `tui/commands.rs` 是斜杠命令注册表（33 个命令：`/help`、`/new`、`/clear`、
  `/sessions`、`/load`、`/save`、`/rename`、`/delete`、`/model`、`/provider`、
  `/settings`、`/think`、`/effort`、`/plan`、`/history`、`/search`、
  `/compact`、`/tools`、`/changes`、`/jobs`、`/undo`、`/redo`、`/export`、
  `/workspace`、`/mcp`、`/allowlist`、`/usage`、`/doctor`、`/automation`、
  `/quit`、`/steer`、`/inject`、`/followup`）；
  `g07_tui_commands.rs` 检查帮助、补全与真实后端。
- `tui/store.rs` 持久化会话，`tui/undo.rs` 做编辑快照，`tui/refs.rs` 注入
  `@file` 引用。

## 本地化

`close-cli/src/i18n.rs` 持有 CLI/TUI 界面与回执文案的九门语言（en、zh、ja、ko、
de、fr、es、pt、ru）。语言解析顺序是 `CLOSE_LANG` → `LC_ALL` →
`LC_MESSAGES` → `LANG` → 英文；地区与编码后缀会被剥离。直接构造 `App` 时默认
为 zh，使既有渲染快照保持一致；`run_tui()` 应用探测到的语言。每个键都有真实的
中文译文（不再有 zh 与英文相同的遗留项），自动化面板使用自己的 `auto.*` 键。
工具行使用共享的 `tool-text.json` 表（中文用 `zh`，其他语言用 `en`）。

## 测试

`launch_contract.rs` 钉住启动拒绝与帮助；`style_contract.rs` 检查终端宽度、
颜色与根帮助 62 行预算；`tui_scenarios.rs` 渲染真实帧；`g07_*_parity.rs` 钉住
CLI/GUI 工具面一致；`v320_cli_i18n.rs` 以九门语言运行真实二进制。
