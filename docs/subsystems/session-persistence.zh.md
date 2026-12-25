# 会话持久化

会话、消息、计划、用量与全文索引存放在同一个 SQLite 数据库中；文件改动存放在
记账与回收站目录中。

## Schema 与搜索

- `close-gui/src/db.rs` 拥有 schema 与迁移。消息通过 FTS5 虚拟表
  `message_fts` 可搜索（不变量 I6）。
- `search_all` 是 GUI 与 `close session search` 共用的统一搜索入口；它查询标题
  与 `message_fts`，返回带消息位置的分组片段，并在写入、分叉、截断、删除与压缩
  过程中保持索引同步。
- `close-gui/src/state.rs` 持有内存中的会话状态并写穿到数据库；旧数据库会被
  迁移，缺失索引会重建而不是返回 500。
- `close-cli/src/tui/store.rs` 通过同样的数据行持久化 TUI 会话，终端与应用共享
  一份历史。

## 记账、回收站与撤销

- `close-core/src/journal/` 在改动发生前记录每个将要写入或删除的文件的原像
  （不变量 I2）。
- 删除移入 `<data>/close_trash/<task>/`；回滚能恢复文件，包括提交中途被强杀
  以及并发提交的情况。
- `close-core/src/paths.rs` 是计算配置、数据、记账、回收站与数据库位置的唯一
  地点；`CLOSE_CODE_HOME` 与 `CLOSE_CODE_DATA_DIR` 可重定向这些位置。

## 导出与离线回放

`close-gui/src/export.rs` 与 `close export` 把会话导出为可离线回放的结构化 JSON
或 Markdown。`close-gui/src/outcome_history.rs` 让回合终态附着在 transcript 上。

## 测试

`journal_isolation.rs`、`journal_midcommit_kill.rs`、`undo_after_restart.rs`、
`close-gui/tests/v312_g08_search.rs` 与 `close-cli/tests/v312_g08_search_cli.rs`
钉住持久化与搜索契约。
