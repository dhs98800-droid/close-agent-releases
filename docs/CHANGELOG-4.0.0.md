# CHANGELOG — 4.0.0

> 发布日期：2026-12-15。版本号在全树统一为 **4.0.0**（根 `Cargo.toml`、`CORE_VERSION`、`tauri.conf.json`、`runtime-manifest`、`runtime-lock/*.json`、`Cargo.lock` 的 close-* 包与各 `HANDOFF.md`）。历史 `CHANGELOG-*.md` 保持原样，不重写。

4.0.0 把 10 条并行的 Agent-Runtime（reference）补齐分支合并为一个集成候选。源码树保持中立、本地优先：没有云账号 / 云登录 / OAuth / 云同步 / 云托管 / 云市场抓取。

- **模型层**：统一通用接口——OpenAI-compatible / Anthropic / Gemini 三种通用 wire 加自定义 `[[gateways]]`，统一凭据引用与能力探测；DeepSeek 与其他供应商同等接入，无专属默认绑定与专项通道。
- **第三方兼容关系**：无第三方源码 / 注释 / 许可复制；保留对 settings-json / hooks-json 方言的兼容解析与外部 `stream-json` / `app-server` 子 agent 协议互操作，均为独立实现，仅用于兼容。
- **合规边界**：历史 3.1.1 文档与旧快照里出现过的第三方名称仅用于能力对比，不代表引入其代码或许可文件。

## 10 路合并（按合并顺序）

| # | 分支 | 主题 | 主要交付 |
|---|---|---|---|
| 1 | `v32-eng-depth` | 工程纵深 / 国际化 / 去云 | 九语言界面（en/zh 完整，ja/ko/de/fr/es/pt/ru 叠加文件覆盖 ≥16% 且缺失回退英文；`i18n-core.js` 切片）、CI 矩阵、benchmarks、39 对双语文档、`local-only-audit.py` / `workflow-audit.py` / `i18n-docs-check.py` 门禁、撤除云账号与云厂商专属通道 |
| 2 | `v312-automation-orchestration` | 自动化 / 持久目标 / 团队 / 工作流 | 13 个自动化工具（schedule_* / goal / team_task_* / workflow / ralph）、定时调度与 RRULE 子集、团队任务板、声明式工作流 DAG、webhook 规则与通知、TUI 自动化面板 |
| 3 | `v32-microkernel-services` | 微内核服务化 / profile / HMR | 服务注册表 + 可逆 effect、插件生命周期、分层 profile（bundle / patch）与配置热重载、`close services` / `close profile`、Services & plugins 面板（本地市场，不做远端云市场） |
| 4 | `tools-parity` | 工具面与执行管线 | 23 个新工具（6 个家族：terminal_* / run_code / present / document_* / session_* / job_*）、`tool_pipeline.rs` 守卫（allow/deny/ask + 参数校验 + 并发安全声明）、SQLite session-query provider、deliverables 持久化 + SSE、`--guard` CLI |
| 5 | `v32-session-events` | 会话事件日志 | append-only `session_events` + 物化投影（messages 等）、写前 checkpoint、旧库 v0→v4 迁移、中断会话恢复、`session log/telemetry/replay/recover` CLI、session-log 面板 |
| 6 | `v32-sandbox-approval` | 内核级沙箱与审批 | 三平台内核沙箱（macOS Seatbelt / Linux bwrap→Landlock / Windows ACL）默认接入、每次调用策略上下文、权限预设（read-only / workspace-write / danger-full-access）、项目信任、审批审计、`permission` / `trust` CLI |
| 7 | `mcp-plugin-eco` | MCP 与插件扩展生态 | 本地 MCP 管理（`close mcp`）、本地插件市场（index.json / 本地包 / hash 校验，无远端抓取）、外部子 agent（stream-json / app-server / acp / agent-sdk）与 `fork_agent`、兼容 hooks（stream-json CLI / App Server 形状）、office CLI 与 renderer、mcp-panel / extensions-panel |
| 8 | `reference-entry-protocol` | 入口与协议 | `ask` 旗标（--json / --output-schema / --cd / --sandbox / --profile / --permission-mode / --approval-policy / --add-dir）、`serve` 守护进程、`sdk`（stdio JSON-RPC + TS SDK）、`acp`、`web`（含 TLS/trusted-host）、通用 `gateway` wire、`auth`（本地凭据存储）、`--guard`、`deliverables` CLI |
| 9 | `v32-agent-loop` | turn/step 状态机 | turn/step 状态机、followup/steer/inject 收件箱、有界滚动并发工具池（并发安全 + 互斥屏障）、模型请求重试策略、loop 日志与 checkpoint store、loop-status 面板 |
| 10 | `ctx-memory-model` | 压缩 / 记忆 / token meter | 压缩引擎（阈值策略、tool-result pruner、overflow 重试上限、checkpoint 格式）、长期记忆存储与 memory_* 工具 + 面板、回放感知 token meter、generic provider 配置（profile headers / 凭据引用）、MCP 记忆参考配置 |

## 合并后的统一口径

- **工具面**：83 个注册内置工具（`BUILTIN_TOOL_NAMES` = 83）——其中 61 个为内置模型可见（`MODEL_EXPOSED_TOOLS` = 61），22 个隐藏名（4 legacy alias + 18 retired）仍按原实现可调用；共享注册表（GUI/CLI/TUI 同一路径）另注册 17 个主机面工具（`HOST_SURFACE_TOOLS`），因此模型在共享注册表固定可见 78 个（`MODEL_VISIBLE_TOOLS_COUNT` = 61 + 17）。`AGENT_ATLAS.md` 的工具表/模块索引/前端文件表/大文件表/协议版本按当前树重录；`prompt_budget` 按真实 78 共享面重录：system prompt 20_778（<21_500）、wire 42_769（<43_500）、REAL 21_254（<22_000），`close-core` 侧内置 61 面上限未放宽。
- **前后端资源共享**：`index.html` 与 `server.rs` 的 `EMBEDDED_ASSETS` 注册全部新脚本（automation.js / session-log.js / loop-status.js / services-panel.js / permission-panel.js / tool-parity.js / memory-panel.js / mcp-panel.js / extensions-panel.js / web-standalone.js / i18n-*.js）；各切片保持 < 4000 行预算，不再放宽门禁。
- **统一凭据与 provider 接缝**：env / keyring / file 引用（CredentialResolver）与持久凭据记录（CredentialStore）合并在一个 `close-core/src/credentials.rs`；provider 构建统一走通用 OpenAI-compatible / Anthropic / Gemini + 自定义 gateway；profile `headers` 与 `api_key_env` 生效。
- **并发与守卫**：`ToolRegistry::execution_mode`（守卫感知，允许/拒绝/询问规则会强制互斥）与 `concurrency_class` 单一来源；agent 循环的滚动并发池与 `on_before_tool` 检查点接线一致（并发池里的调用同样先过 checkpoint）。
- **会话事件与压缩**：GUI / TUI 的压缩摘要写入改为走 `session_events`（`compaction/start` + `compaction/summary` + `compaction/end`）事件溯源；自动压缩主循环仍保留原有 `compact_messages` 折叠链路并叠加压缩引擎策略。
- **去云 / 去账号**：删除 `credentials.rs` 中未使用的 `OAuthToken` 枚举变体及映射；删除 "OAuth-style grant / DeepSeek 账号登录" 注释；删除 Cloudflare Workers AI 厂商行；`local-only-audit.py` 0 违规。
- **CLI 统一**：`webhook` 命令合并两处实现——规则引擎子命令（create/edit/delete/trigger/notifications/read）保留，`list` 同时列出本地出站端点，`test` 支持位置参数规则 id 或 `--id <endpoint>` 出站测试。

## 4.0.0 质检修复与交付收尾

- **F1 CLI 自动化总览**：新增顶层 `close automation [schedules|goals|team|workflows|webhooks] [--json]`，与 `close schedule|goal|team|workflow|webhook` 同源（汇总 schedules/goals/team/workflows/webhooks，JSON 与独立子命令一致）。
- **F3 主题切换**：GUI 顶栏提供 **light / dark / follow-system（跟随系统）** 主题；选择持久化，跟随系统会响应系统外观变化，深色样式由 CSS 变量覆写。
- **F5 GUI 导出**：命令面板与会话行菜单新增导出 JSON / Markdown，调用 `GET /api/sessions/{id}/export?format=json|md`，与 `close export` 共用 `export_session`/`render` 实现。
- **复核 P2 修复**：`/api/workspace/exec` 未传 cwd 时使用工作区根而不是进程 current_dir，并遵循会话有效沙箱策略（N1）；`/compact` 以压缩开始时的 seq 边界折叠历史，保留摘要期间新写入的消息（N2）；重复 `/compact` 只保留最新检查点（N4）；workflow shell 模板改用结构化 stdout，不再被类似 `stderr:` / `[journal]` / `[sandbox` 的输出行截断（N6）。

## 已知限制

- 自动化时区为固定偏移 + 常用 IANA 名称偏移表（无完整 tzdata/DST 过渡）；RRULE 为有界子集（拒绝 SECONDLY / BYSECOND / BYYEARDAY / BYWEEKNO）。
- Workflow 是声明式 JSON DAG（agent / tool / shell / map），不等同 reference 的 JS/PTC 沙箱脚本运行时。
- Webhook 规则 secret 明文存于本地数据目录 JSON（无额外加密）；投递为 at-least-once。
- 外部子 agent（stream-json / app-server / acp / agent-sdk）需要本机安装对应 CLI；协议以 mock 二进制端到端验证，未逐一联调真实第三方 CLI 版本差异。
- ACP：未实现每会话 MCP 挂载与 image/audio prompt；TS SDK 未在本机（无 node/npm）做运行时 typecheck/测试。
- serve 守护进程仅 TCP（无 Unix socket）；审批等待不跨重启持久化；事件日志无环形淘汰。
- web：无 PWA manifest / service worker；TLS 自动化测试仅手工冒烟。
- 文档转换 / 渲染的 LibreOffice / poppler 外部 renderer 本机未安装，只验证了 typed OFFICE_UNAVAILABLE 路径；内置预览为 HTML/text（ASCII 预览字体，中文占位）。
- `run_code` 每次调用独立 JS Context（暂不跨调用保留变量/函数）。
- `close-core update_contract::the_helper_performs_a_real_swap_and_reports_healthy` 是已知环境性 boot-timeout（与本次集成无关）。
- 七门叠加语言（ja/ko/de/fr/es/pt/ru）为核心切片 + 常用面板的真实翻译（每门 ≥16% 覆盖率），未翻译键回退英文；en/zh 为完整字典且禁止重复键。
- 历史 `docs/evidence/` 下的日志与旧 `CHANGELOG-*.md` 是历史记录，保留 3.1.1 字样，不随本次升版改写。
