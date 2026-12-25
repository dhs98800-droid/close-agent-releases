# Close Agent 4.2.0

4.2.0 的重点是让 CLI 追平 GUI 设置面，并继续优化 Close (Beta) 本地编排。本版不引入任何云端能力、账号登录或云厂商适配；源码树保持平台中立。

## 1. CLI 追平 GUI 设置与命令面（第一优先级）

- **对照清单**：`docs/CLI-GUI-PARITY-4.2.0.md` 逐项列出 GUI 设置面板各分区/路由与 CLI 的对应关系、本次补齐项、修正的语义不一致，以及仍需 GUI 的窗口级路由与原因。`close-cli/tests/v300_cli_parity.rs` 的 PAIRS/GUI_ONLY 表同步更新（`/api/image`、`/api/vendors`、`/api/net/egress`、`/api/update/status`、`/api/permission/rules` 均改为有 CLI 命令）。
- **`close settings show/set` 覆盖设置面板全部字段**：补齐 `base-url`、`api-key`（只回显掩码、拒绝掩码写入）、`autonomy`、`trust-mode`、`workspace`、`python-path`、`confirm-timeout`、`cap-cloud`/`cap-local`、`search-endpoint`/`search-provider`/`search-key`/`search-url`/`search-endpoints`、`judge-enabled`/`judge-timeout-ms`、`net-mode`/`net-allow`、`approval-policy`；修正 `theme` 接受 dark/auto、`intercept` 接受 auto、`max-steps 0` 语义为不限、`model`/`base-url`/`wire` 同步活动 profile、`max-tokens` 保持 1024–131072 校验、秒/毫秒键兼容 `600s`/`3500ms` 写法。所有错误均说明规则且不落盘。
- **修复 core 配置清空缺陷**：`config.toml` 保存时未知键合并会把 TOML 无法表示的 `None` 字段（`python_path`、`max_steps`、`context_window`、`cap_cloud`、`cap_local`、`api_key_ref`、`search_endpoint`、`default_preset` 等）从旧文件复制回来，导致 GUI/CLI 清空设置不生效；现统一移除这些键（`close-core/src/config/loading.rs`）。
- **新增命令**：
  - `close models edit <name> ...`（模型页编辑能力；能力开关支持 `--vision off` 与省略值=on）；
  - `close vendor list|set|delete`（自定义厂商预设，复用 core 校验与删除时的 dialect 钉住逻辑）；
  - `close image show|set|test`（图像生成端点，key 不回显；test 复用同一 probe）；
  - `close permission rules list|set`（命令前缀 allow/deny 表，与 GUI 共用 `close-core` 的校验/读写实现）；
  - `close net status|egress`；`close tools stored|delete`；`close auth migrate|retry` 及 `auth status` 增补 key_slots/state；
  - `close update status|download|cancel`；`close session cancel <id>`；
  - Close (Beta)：`close --new`、`close item status <id> <status>`、`close item cancel <id> <session>`，`close --status` 与 `close item show` 显示任务结果。
- **帮助/补全/文档同步**：clap 命令树、`close completions bash|zsh|fish` 自动包含新命令；`docs/cli/reference.md`/`.zh.md` 与 i18n 记录同步；TUI 设置页只读提示与 intercept 显示修正为与 CLI/GUI 一致；新增 `close-cli/tests/v420_cli_gui_parity.rs`（15 个用例，真实二进制 + 隔离目录 + 本地 loopback 模拟 app 路由）。

## 2. Close (Beta) 优化（第二优先级）

继续保持 Beta 标识，无任何云端能力。本版修复真实缺陷并让 CLI 可见面与 GUI rail 一致：

- **复核中断不再丢弃已完成任务**：应用退出时处于 `reviewing` 的任务在重启收敛中改为回到 `done` 并记录 "Review interrupted"（原实现标为 `stopped`，已完成的工作会被判失败、事项永远无法完成）；仍在运行的 queued/running/needs_you 任务仍按原规则标 `stopped`。
- **完成汇总令牌**：`take_summary_token` 排除仍有 `planned` 任务的事项；新增 `release_summary_token`，运行时拒绝汇总回合时令牌归还，可再次触发（原实现被永久消费）。`close_status` 不再把任务结果截断到 160 字符、brief 截断到 1200 字符（改为完整结果与 6000 字符尾部并显式标注截断），摘要回合能看到“未验证”细节。
- **计划校验**：`plan_tasks` 拒绝空白任务标题且不破坏旧计划。
- **CLI 可见面**：`close --status` 与 `close item show` 打印每个任务的结果（与 GUI rail 一致）；`close --new` 新建 Close 工作线；`close item status/cancel` 可直接操作事项与任务。
- **测试**：`close-gui/tests/v420_close_mode.rs`（5 个用例）。

## 3. 截图工具（第三优先级，本版未完成，如实遗留）

按审计报告（`screenshot` 自 1.0.92 起仅附加已有图片、无本地截屏；视觉桥接丢失 `saved_path`/`image` 行、MIME 只看扩展名、GUI 工具卡空格路径二次编码、相对路径按进程 cwd、截断图片当成功、旧参数静默忽略、手册/描述矛盾等）本轮因时间优先级未实施修复，保持现状并在本版作为遗留项记录；4.1.1 行为不变。

## 4. 版本与元数据

- 全域版本 4.2.0：根与成员 `Cargo.toml`、`Cargo.lock`、`CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、SDK 清单（`sdk/python/pyproject.toml`、`sdk/ts/package.json`）、`COMMIT.txt`、`AGENT_ATLAS.md`、`AI_HANDOFF.md`、`docs/ARCHITECTURE.md`、`README.md`、`docs/README.md`、`docs/HANDOFF.md`、`docs/v3/INSTALL.md`、`gen_handoff.py`，并重生成全部 `HANDOFF.md`。
- `v110_prompt_pack` 快照仅因提示词头部版本串 4.1.1 → 4.2.0 移动，按既有规则重录三组哈希，未放宽断言或预算。
- 交付：DMG 与把该 DMG 压缩后的 ZIP 一同交付，另含源码包 ZIP、安装说明与 REVIEW-PROMPT；全部文件记录大小与 sha256。

## 5. 验证

- 全量 `cargo test --workspace --no-fail-fast`（隔离 `CLOSE_CODE_HOME`/`CLOSE_CODE_DATA_DIR`、`CLOSE_CODE_KEYRING=memory`、`--test-threads=1`）：见交付日志。
- 门禁：platform-audit、doc-claims、map-check、local-only-audit、i18n-docs-check、workflow-audit、generate-runtime-lock --verify、brand-check、check-pin、scripts/tests 全部 0 不符；自研源码单文件 ≤10000 行；clean HEAD 打出的源码包通过 `verify-source-package.py`。
- 安装：`/Applications/Close Agent.app` 版本/codesign/`close --version`/build-info 核对；安装前后 `~/.close-code/config.toml` sha256 不变。
