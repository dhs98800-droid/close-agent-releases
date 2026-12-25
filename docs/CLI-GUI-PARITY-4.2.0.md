# CLI 与 GUI 设置/命令对照清单（4.2.0）

本清单逐项比对 GUI 设置面板（`close-gui/web/index.html` 的 9 个分区与
`close-gui/src/server/*.rs` 的 `/api/*` 路由）与 CLI 现有命令/子命令/参数，
记录哪些已有、哪些本次补齐、哪些修正了语义不一致，以及仍需 GUI 的项与原因。
回归测试：`close-cli/tests/v420_cli_gui_parity.rs`。

## 1. 设置读写（`close settings show` / `close settings set`）

| GUI 设置（分区） | GUI 字段/接口 | CLI（4.2.0） | 状态 |
|---|---|---|---|
| 通用·主题 | `theme` light/dark/auto | `settings set theme light\|dark\|auto\|cli` | 已有，补齐 dark/auto（4.1.1 只接受 light/cli，语义不一致） |
| 通用·最大输出 | `max_tokens` 1024–131072 | `settings set max-tokens` | 已有，同范围校验 |
| 通用·工作区 | `workspace`（存在目录、非根、非受限） | `settings show workspace` / `set workspace <dir\|none>` | 新增，复用 `path_policy` 校验 |
| 通用·子代理并发 | `cap_cloud` / `cap_local`（空/0=∞） | `settings set cap-cloud\|cap-local <n\|auto\|unlimited>` | 新增；并修复清空字段（None）被 `config.toml` 旧键合并回来的 core 缺陷 |
| 通用·Python | `python_path` | `settings set python-path <path\|auto\|none>` | 新增；清空为 auto 现在真正写回 |
| 通用·最大步数 | `max_steps`（0=不限） | `settings set max-steps <n>`（0=default） | 已有，改为与 GUI 相同的 0=不限（旧实现写入 Some(0)） |
| 通用·搜索 | `search_endpoint/provider/key/url/endpoints` | `settings set search-endpoint\|search-provider\|search-key\|search-url\|search-endpoints` | 新增；search-key 只回显掩码、拒绝掩码写入 |
| 通用·声音/待办悬浮按钮 | `sounds_enabled` / `todo_fab_enabled` | `settings set sounds\|todo-fab on\|off` | 已有 |
| 通用·自动更新 | `update.enabled/interval/source/pubkey` | `settings set auto-update\|update-check-hours\|update-source\|update-pubkey` | 已有（复用 `update::apply_setting`） |
| 模型 | `base_url/api_key/model/wire_api` | `settings set base-url\|api-key\|model\|wire` | 新增 base-url/api-key；model/base-url/wire 同步活动 profile（与 GUI 保存一致，旧 CLI 改 model 会清空 active_profile） |
| 模型·能力开关 | `vision/video/audio` | `settings set vision\|video\|audio on\|off` | 已有（4.0.2 引入） |
| 模型·思考 | 活动 profile `reasoning/effort` | `settings set thinking\|effort` | 已有 |
| 模型·上下文 | `context_window` | `settings show context` / `set context <tokens>` | 已有；show 改为回显有效值（与 GUI `SettingsView.context_window` 一致） |
| 安全·沙箱 | `sandbox` read-only/workspace/danger | `settings set sandbox` | 已有；补 `apply_sandbox_runtime` |
| 安全·审批档位 | `intercept` auto/smart/block/off | `settings set intercept auto\|smart\|block\|off` | 已有；补齐 `auto`（旧 CLI 拒绝 GUI 可写的值），show 显示 auto |
| 安全·审批策略/超时 | `approval_policy` / `approval_timeout_secs` | `settings set approval-policy ask\|never` / `approval-timeout` | approval-policy 新增；超时键兼容 `600s` 写法 |
| 安全·风险裁判 | `judge_enabled` / `judge_timeout_ms` | `settings set judge-enabled on\|off` / `judge-timeout-ms <ms>` | 新增（0=默认 2000，最大 60000，不截断） |
| 安全·单回合时限 | `max_turn_secs` | `settings set max-turn-secs` | 已有 |
| 安全·自主级别/信任模式 | `autonomy_level` / `trust_mode` | `settings set autonomy cautious\|balanced\|full` / `trust-mode on\|off` | 新增 |
| 安全·确认倒计时 | `confirm_timeout_secs` | `settings set confirm-timeout <n>s` | 新增 |
| 安全·出站网络 | `net_mode` / `net_allow` | `settings set net-mode off\|log\|strict` / `net-allow <hosts>` | 新增，并立即 `install_net_policy` |
| 安全·权限预设/项目信任 | `/api/permissions/*` `/api/project/trust` | `close permission show\|catalog\|use` / `close trust list\|show\|set\|clear` | 已有 |
| 安全·安全检查允许列表 | `allowlist` | `close allowlist [list\|add\|remove]` | 已有 |
| 顾问 | `/api/advisor` | `close advisor status\|ask\|use\|on\|off` | 已有 |

## 2. 模型管理（GUI 模型页 → `close models`）

| GUI 操作 | CLI（4.2.0） | 状态 |
|---|---|---|
| 列出模型与当前激活 | `models list` | 已有 |
| 发现可用模型 | `models discover` | 已有 |
| 新增模型（端点/模型/wire/上下文/能力开关/激活） | `models add` | 已有 |
| 编辑已有模型（改端点、模型、wire、上下文、vision/video/audio 开关） | `models edit <name> [--vendor ... --base-url ... --model ... --api-key ... --wire ... --context ... --vision on\|off --video ... --audio ... --activate]` | **新增**；激活中的 profile 同步 `[model]` |
| 切换/删除 | `models use` / `models remove` | 已有 |

## 3. 原本仅 GUI 的设置面板操作（本次补齐）

| GUI 分区/路由 | CLI（4.2.0） | 说明 |
|---|---|---|
| 模型页·自定义厂商预设 `/api/vendors` | `close vendor list\|set\|delete` | 与 GUI 同一校验（`VendorPreset::normalized` + `validate_catalog`），删除时把受影响 profile 的 dialect 钉住 |
| 设置·图像生成 `/api/image`、`/api/image/test` | `close image show\|set\|test` | 只写 `[image]`，key 只回显 has_key；test 复用 `generate_image::probe` |
| 安全·权限规则 `/api/permission/rules` | `close permission rules list\|set --allow … --deny … [--json]` | 与 GUI 共用 `close-core` 校验/读写（`permission-rules.json`），整表替换语义一致 |
| 安全·最近出站 `/api/net/egress` | `close net status\|egress` | 读同一 `[net]` 配置与本进程 egress 环 |
| 工具页·持久化工具 `/api/tools` | `close tools stored` / `close tools delete <name\|path>` | 只允许删除 tools 目录内文件；配额 125 同 GUI |
| 安全·钥匙串 `/api/settings/keyring*` | `close auth status\|migrate\|retry` | status 增补 state/key_slots/persistent；migrate 复用 `secrets::migrate_config_file`，memory store 明确拒绝 |
| 更新芯片 `/api/update/status\|download\|cancel` | `close update status\|download\|cancel` | 走运行中应用的同名路由 |
| Close (Beta) 会话与事项 | `close --new`、`close --status`（含任务结果）、`close item status <id> <status>`、`close item cancel <id> <session>`、`close item show`（含任务结果） | 与 GUI rail/侧栏调用同一路由或同一 SQLite 表 |
| 会话取消 | `close session cancel <id>` | 调用 `POST /api/sessions/{id}/cancel` |

## 4. 仍需 GUI（或为窗口状态）的路由与原因

`close-cli/tests/v300_cli_parity.rs` 的 `GUI_ONLY` 表保留这些 route 及其理由：
事件流、窗口布局（workbench/canvas/sidechat）、浏览器资源与一次性 asset token、
拖拽上传、首启向导的本地探测/连接测试/选目录、窗口内审批/ask 应答、取消当前窗口
回合、硬件/平台展示、声音资源、tokenizer 计数、难度估算、任务卡/会话活动状态、
工作台标签。它们都是窗口/进程内状态，或数据已由已有 CLI 命令覆盖
（如 `/api/preimage` 由 `close changes --json` + `undo` 覆盖）。
图表/画布与文件夹分组属 GUI 交互形态，CLI 以平面列表与 JSON 输出覆盖数据面。
