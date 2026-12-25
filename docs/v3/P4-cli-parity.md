# P4 · CLI 对等比对表（2026-12-11）

判据：GUI 能做的每一条，CLI 都要有对应动词，且每行有集成测试名。

**2026-12-17 4.0.2 复核**：原先右列写「—」的行已由 `close-cli/tests/v300_cli_parity.rs`、
`v311_cli_p1.rs`、`v312_cli_p2.rs`、`v32_sandbox_cli.rs`、`v32_eco_cli.rs`、`v306_update_e2e.rs`
等集成测试覆盖（见下表右列）；GUI 的 fork 入口已由会话日志抽屉的「分叉会话」
（`close-gui/web/session-log.js`）提供，侧边栏行菜单未单独放 fork。

| 能力 | GUI 入口 | CLI 动词 | 集成测试 |
|---|---|---|---|
| 会话列表 | 侧栏 | `close session list` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain`、`v312_cli_p2` |
| 新建会话 | 新的任务 | `close session new` | `v311_cli_p1::session_fork_and_revert_accept_the_printed_8_char_id`、`v312_cli_p2` |
| 重命名 | 行内重命名 | `close session rename` | `v300_cli_parity::rename_rejects_an_unknown_session_instead_of_pretending`、`v312_cli_p2::session_rename_rejects_blank_and_archive_checks_existence_not_title` |
| 置顶 | ⋯ 菜单 | `close session pin` | `v300_cli_parity::session_verbs_reject_an_id_that_does_not_exist` |
| 归档 | ⋯ 菜单（R14-F 补的「归档」项） | `close session archive` | `v312_cli_p2::session_rename_rejects_blank_and_archive_checks_existence_not_title` |
| 删除 | ⋯ 菜单 | `close session delete` | `v300_cli_parity::session_verbs_reject_an_id_that_does_not_exist` |
| 分支 fork | 会话日志抽屉「分叉会话」（`session-log.js`） | `close session fork` | `v311_cli_p1::session_fork_and_revert_accept_the_printed_8_char_id`、`v32_session_events_cli` |
| 搜索 | 搜索框 | `close session search` | `v312_g08_search_cli`、`v312_g08_probe_cli` |
| 后台任务 | 顶栏 Jobs | `close jobs` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain` |
| 变更/交付物 | 顶栏交付 N | `close changes` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain`、`v312_cli_p2::undo_accepts_a_unique_short_task_id_and_changes_clears_undoable` |
| 文件浏览 | 工作台 文件（只读树） | `close files` | `v300_cli_parity::files_cat_rejects_a_missing_file`、`the_previously_untested_verbs_either_answer_or_explain` |
| 工具清单 | 设置 工具 | `close tools` | `g07_tool_surface_parity`、`style_contract::tools_uses_prompt_blocks_and_all_shows_more` |
| 模型 | 设置 模型 | `close models` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain`、`style_contract` |
| 权限规则 | 设置 安全 | `close allowlist` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain` |
| 技能 | — | `close skill` | `v312_cli_p2::skill_validate_*` |
| 计划 | 计划条 | `close plan` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain` |
| MCP | 设置 | `close mcp` | `v32_eco_cli`、`v312_cli_p2::mcp_list_exits_non_zero_when_a_server_fails` |
| 用量 | 顶栏/设置 | `close usage` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain`、`style_contract` |
| 更新 | 更新 chip | `close update` | `v306_update_e2e`、`v312_cli_p2::update_install_*` |
| 撤销 | 审计卡 | `close undo` | `v300_cli_parity::undo_rejects_an_unknown_task`、`v312_cli_p2::undo_task_json_flag_prints_json_failure` |
| 沙箱档位 | 设置 安全 | `close sandbox` | `v32_sandbox_cli` |
| 任务看板 | — | `close tasks` | `v300_cli_parity::the_previously_untested_verbs_either_answer_or_explain` |

## 3.1 范围（本轮明确不做，别当已完成）

- **工作台文件树「发给模型」**：3.0 的文件树是只读的（`close-gui/web/workspace.js:7`
  自述 read-only，`#ws-files-list` 里没有任何动作按钮）。把文件引用插进对话
  属于 **3.1 范围**，本轮不实现，界面上也不留会让人以为可以发的入口。
- **GUI 的归档 / 分支入口**：归档本轮补上（会话行菜单）；分支仍是 3.1 范围，
  上表已标「GUI 不支持」，后端 `POST /api/sessions/{id}/fork` 与 CLI
  `close session fork` 都在，缺的只是历史条目上的一个动作。

## 核验方式

- CLI 动词：`grep -oE 'name = "[a-z][a-z-]*"' close-cli/src/main.rs`，逐个确认存在。
- GUI 入口：`close-gui/web/index.html` 的元素 id（`#settings-btn`、`#jobs-chip`、`#changes-chip` 等）。
- 测试名：`close-cli/src/parity.rs` 里的函数名；「—」表示没有对应测试。

## 已知缺口（按判据逐条，2026-12-17 复核）

- 可触发：CLI 动词全在。
- 可观察：`close <verb>` 输出可读；`v300_cli_parity` 对每个动词要求非空输出，失败时必须说明原因。
- 可失败：已覆盖 `session show/delete/archive/fork/pin/rename`、`files cat`、`undo`、
  `settings set`、`skill validate`、`mcp list` 等失败路径（见 `v300_cli_parity`、`v312_cli_p2`）。
- 保留（GUI 侧）：侧边栏会话行菜单未单独放 fork（抽屉内已有入口）；工作台文件树仍为只读浏览，
  「发给模型」未做（`workspace.js` 无该动作，界面上也没有误导入口）。
