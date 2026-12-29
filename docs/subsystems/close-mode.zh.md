# Atelier 编排（旧 Close 模式）

Atelier 是 Close Agent 正式的本地自治与编排模式：围绕模型角色运行的确定性内核
（冻结契约、哈希链账本、可执行验收门禁、见证、落地），由 `close super` 与
`close mission` 驱动，GUI 的 **Atelier** 入口打开只读任务工作区。旧 Close 对话
模式（items → tasks → brief）已在 GUI 中禁用；`close close` 与 `close item` 仅保留
为兼容命令，其数据模型用于迁移。

## 数据模型

- `close-gui/src/items.rs` 拥有与应用其余部分同一个 SQLite 数据库中的 item 行；
  `close item list|show|new` 读写同一批行。
- `close-gui/src/close_ops.rs` 是本地编排器：计划步骤、派发给 worker 会话，并把
  结果写回 item。
- `close-gui/src/db.rs` 在会话之外存储 items、tasks 与 brief。

## 派发与状态

`close item dispatch` 请求运行中的应用启动会话；新开的 CLI 进程不是 agent，
所以派发绝不会假装在 CLI 本地运行了一个回合。GUI 的 `close-rail.js` 与
`sidebar-ia.js` 渲染同一批 item；CLI 的 `close` 子命令打开同一个对话，可以
发送回合或显示状态（`--status` 打印 item、tasks 与 brief）。

Atelier 使命提示词与旧编排契约只为各自的会话注入，普通聊天不会为编排提示词付出
token。任务
状态由运行时写入并从数据库读回，UI 不会自行推断。

## 测试

`close-gui/tests/v312_close_mode_deep.rs`、`v140_items_sidebar.rs`、
`v305_todo_fab.rs` 与 `close-cli/tests/v312_close_cli_status.rs` 钉住旧兼容层，
而 `close-gui/tests/v510_mission_view.rs`、`close-cli/tests/v510_atelier_e2e.rs`
与 `v500_super.rs` 钉住 Atelier。
