# Close (Beta) 编排

Close (Beta) 是本地编排模式：一个持久对话（item），其状态由 GUI、CLI 与 TUI
共享。当前版本继续保留 Beta 标识，同时持续加固它的行为。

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

运行时只为 Close 会话注入编排契约，普通聊天不会为编排提示词付出 token。任务
状态由运行时写入并从数据库读回，UI 不会自行推断。

## 测试

`close-gui/tests/v312_close_mode_deep.rs`、`v140_items_sidebar.rs`、
`v305_todo_fab.rs` 与 `close-cli/tests/v312_close_cli_status.rs` 钉住 item
归属、状态回写、派发诚实性与 CLI 状态输出。
