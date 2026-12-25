# AGENT ATLAS — 目录与职责图谱

> 仓库地图：按目录与模块列出职责、改动入口与维护约束。
>
> - **版本 4.4.0**。版本的唯一权威是根 `Cargo.toml` 的 `[workspace.package] version`；
>   本文件只在上一行引用它，不另立数字。
> - **本文件受机器校验**：`python3 scripts/map-check.py` 断言顶层目录、workspace 成员、
>   工具名与本文件一致，并断言本文件提到的每条路径都真实存在。退出非 0 = 地图已失效。
> - 权威分工（同一件事只在一个文件里写）：
>
> | 主题 | 唯一权威 |
> |---|---|
> | 不变量 I1–I9 | `docs/ARCHITECTURE.md` |
> | 目录归谁、逐目录/逐模块职责、no-go、改 X 动哪里 | 本文件 |

## 0. 使用说明

1. 大文件建议先按函数名或关键字 `grep` 定位，再分段阅读（§1）。
2. 每个 crate 的职责以它自己的 `src/lib.rs` 模块文档和 `Cargo.toml` 为准；本文件是索引，不是定义。
3. 目录级 `README.md` 是二级地图。它和代码冲突时以代码为准，并回头修地图。
   `map-check` 只校验本文件，不校验 README，因此 README 可能滞后；发生冲突时以代码为准。

## 1. 大文件清单（≥90 KB，4.1.0 实测）

判据是**阈值**，不是名单：凡是 ≥90 KB 的源文件都建议分段阅读。4.1.0 先把 close-core 的巨石按职责拆成
模块目录（§4.10），`agent.rs` 拆为 `agent/`（主循环 `agent/run_loop.rs` 仍是单方法大头）、
`openai_provider.rs` → `openai_provider/`、`config.rs` → `config/` 等；单文件行数红线 10,000 行。
下面 15 个文件（8 个 `.rs` + 7 个前端）仍跨过 90 KB，文件较大，建议先 `grep` 函数名再读对应区间。

统计范围：`close-*/src` 与 `close-gui/web` 下的 `.rs/.js/.css`，不含 vendored `*.min.*`、不含 `tests/`。
体积随提交漂移，**阈值仍然成立**：新文件跨过 90 KB 就该进这张表。

| 文件 | 体积 | 是什么 |
|---|---|---|
| `close-gui/web/style.css` | 289K | 全部样式与动效 token（不变量 I5） |
| `close-gui/src/runtime.rs` | 230K | agent worker 线程 |
| `close-core/src/agent/run_loop.rs` | 218K | ReAct 主循环方法 `run_from`（从原 `agent.rs` 拆出） |
| `close-gui/src/db.rs` | 175K | SQLite + FTS5 |
| `close-cli/src/tui/app.rs` | 171K | 三栏 TUI 主体 |
| `close-gui/web/i18n-core.js` | 170K | en/zh 完整字典（1626 键） |
| `close-gui/web/app-tools.js` | 168K | 前端第 3 片 |
| `close-gui/web/app-chat.js` | 167K | 前端第 2 片 |
| `close-gui/web/app-shell.js` | 159K | 前端第 5 片 |
| `close-gui/src/session_log.rs` | 154K | append-only `session_events`、投影、replay/recover |
| `close-gui/web/app-sessions.js` | 129K | 前端第 4 片 |
| `close-gui/src/workspace.rs` | 124K | 工作空间第二监听口 |
| `close-gui/web/tool_card.js` | 99K | 工具卡单一构建器 |
| `close-cli/src/tui/render.rs` | 96K | TUI 绘制（automation 面板等） |
| `close-gui/src/jobs.rs` | 95K | 后台任务 `bg_*` 与 runner |

## 2. 顶层目录（map-check 逐个核对）

| 目录 | 归谁 | 依据 / 注意 |
|---|---|---|
| `.github/` | CI 与两平台构建 | `.github/workflows/ci.yml` 四个 job：`test`（macOS+Windows 各跑 `cargo test --workspace`，clippy 栏只警告不拦）、`linux-compiles`（只在 Linux 跑 `cargo check --workspace --all-targets`，是编译门不是发布声明）、`static-gates`（platform-audit / doc-claims / map-check / 门禁自测 / runtime-lock `--verify` / 先打源码包再验）、`ui-acceptance`（macOS WebKit 跑 lifecycle）；发布构建仍必须走 `build.sh`/`build.ps1` 单一入口 |
| `build/` | 依赖清单与目标矩阵 | `build/targets.toml`（目标）、`build/runtime-manifest.toml`（资源）、`build/runtime-lock/`（sha256 钉死） |
| `close-abi/` | WASM 插件 ABI v1 | `close-abi/src/lib.rs` 的 `ABI_VERSION` 是唯一版本源 |
| `close-app/` | Tauri 壳 + 打包 + 资源 | `close-app/tauri.conf.json`、`close-app/build.rs`、`close-app/capabilities/` |
| `close-app-server/` | 前后端共享的 App Server 协议 | `close-app-server/src/protocol.rs` 的 `PROTOCOL_VERSION`；**不依赖内核**，前端可只依赖它 |
| `close-cli/` | `close` 命令 + TUI | `close-cli/src/main.rs` 子命令表 |
| `close-core/` | 内核：循环/工具/提供方/安全/撤销/上下文 | §4 |
| `close-dist/` | 只放 `DIST_VERSION` | `close-dist/src/lib.rs` 明说打包在 `scripts/` 与 `close-app/` |
| `close-gui/` | 本地 axum 服务 + 内嵌前端 | §6 |
| `close-lsp/` | LSP 客户端 | `close-lsp/src/lib.rs`：LSP 优先，单次查询 `QUERY_TIMEOUT` = 5 s 后回退文字（500 ms 是 v1.0.104 的旧值，早已放宽）；`CLOSE_LSP=0` 关闭 |
| `close-mcp/` | MCP 双向（client + server） | `close-mcp/src/lib.rs`；工具名 `mcp__<server>__<tool>` |
| `close-microkernel/` | L1 微内核 | `close-microkernel/src/kernel/`、`close-microkernel/src/capability/`、`close-microkernel/src/scheduler/`、`close-microkernel/src/syscall/` |
| `close-plugins/` | wasmtime 插件宿主 + 签名 | `close-plugins/src/host.rs`、`close-plugins/src/manager.rs`、`close-plugins/src/sign.rs` |
| `close-runtime/` | 把内核 + 插件管理器装配成 Runtime | `close-runtime/src/runtime.rs` |
| `sdk/` | 轻量 TS 与 Python SDK（驱动 `close sdk`） | `sdk/ts/src/`、`sdk/python/src/close_sdk/`、`sdk/python/tests/test_sdk.py` |
| `docs/` | 架构、协议、状态、证据 | §9 |
| `evals/` | 离线评测：任务 + fixture + 场景台 | `evals/tasks/`、`evals/fixtures/`；`evals/scenarios/`（`run_scenarios.py` + `stub_model.py`，长跑口径）；`evals/ui/`。全部不进产品构建 |
| `examples/` | `hello_plugin`：最小 WASM 插件 | workspace 成员，见 §3 |
| `novel/` | 一篇短篇（`novel/回声校准.md`） | **不是技术文档、不参与构建**，排查问题时跳过 |
| `benchmarks/` | 能力與性能基準（13 條真實用戶路徑、預算門禁、報告） | `benchmarks/run.py`、`benchmarks/budgets.json`、`benchmarks/support/harness.py` |
| `scripts/` | 打包、抓资源、审计 | §9 |
| `skills/` | `SKILL.md` 技能包（随仓库的包目录） | 运行时 `use_skill` 读三处：已安装插件自带的 skill 根 → `~/.close-code/skills/` → `<workspace>/.close/skills/`（后者覆盖前者）；v4.1.0 起每回合由 `close-core/src/skill_route.rs` 按 name/description/triggers/tags 自动匹配并注入 hint 或 auto 加载。仓库这个 `skills/` 是随树发布的包，不是运行时根；契约在 `close-core/src/skill_pack.rs` 与 `docs/SKILLS.md` |
| `tests/` | 真机 UI 验收 | `tests/ui/run_acceptance.sh` + `tests/ui/wkcheck.swift` 驱动 WKWebView 并出 PNG |
| `tools/` | `tools/sfx` 自解压打包助手 | **刻意在 workspace 外**（根 `Cargo.toml` 的 `exclude`），别加进 members |

## 3. workspace 成员（map-check 与根 `Cargo.toml` 对账）

<!-- map:crates -->
| 目录 | 包名 | 职责 | 依据 |
|---|---|---|---|
| close-microkernel | close-microkernel | 任务/能力/IPC/调度/syscall/platform | `src/kernel`、`src/syscall` |
| close-abi | close-abi | 插件 ABI v1 契约（非 Cap'n Proto） | `src/lib.rs` 的 `ABI_VERSION` |
| close-app-server | close-app-server | App Server 线协议与握手 | `src/protocol.rs` |
| close-core | close-core | 内核 | §4 |
| close-mcp | close-mcp | MCP client/server | `src/client.rs`、`src/server.rs` |
| close-lsp | close-lsp | LSP 客户端 | `src/lib.rs` |
| close-runtime | close-runtime | 内核 + 插件的装配 | `src/runtime.rs` |
| close-cli | close-cli | CLI + TUI | `src/main.rs`、`src/tui` |
| close-gui | close-gui | 本地服务 + 内嵌前端 | §6 |
| close-app | close-app | Tauri 壳与打包 | `tauri.conf.json`、`build.rs` |
| close-plugins | close-plugins | wasmtime 宿主 + ed25519 签名 | `src/host.rs`、`src/sign.rs` |
| close-dist | close-dist | 只有 `DIST_VERSION` | `src/lib.rs` |
| examples/hello_plugin | hello_plugin | 最小 WASM 插件示例 | `src/lib.rs` |
<!-- /map:crates -->

`tools/sfx` 有 `Cargo.toml` 但不在 members：根清单显式 `exclude` 它，否则
`cargo build --workspace` 会给每个目标都编一个不需要的 helper。

## 4. close-core — 内核（99 个顶层模块 + 19 个子目录，按职责分组；4.1.0 巨石拆分）

> `src/lib.rs` 声明模块并钉住 `CORE_VERSION`（有测试保证它跟 workspace 版本同步）。

### 4.1 循环与回合

| 模块 | 职责 |
|---|---|
| `agent/` | ReAct 主循环：`mod.rs` 类型/常量，`run_loop.rs` 主循环 `run_from`，`builder.rs` 构造与配置，`request.rs` 请求重试，`compaction.rs` 压缩/摘要入口，`checkpoint.rs` 检查点摘要，`context.rs` 预算，`wire.rs` wire 配对，`evidence.rs` 证据，`config.rs` 配置辅助，`prompt.rs` 系统提示词，`permissions.rs` 审批门，`tools.rs` 工具执行，`media.rs` 视觉/媒体，`state.rs` 状态，`tests.rs` + `tests/` 单测 |
| `turn_clock.rs` | 回合墙钟，从 step 循环**外部**执行 |
| `turn_outcome.rs` | 回合终态 + 支撑证据 |
| `session_kernel.rs` | 并行会话内核：每会话独立取消令牌 |
| `subagent_pool.rs` | 子 agent 并发上限、有界队列、聚合 |
| `worktree.rs` | 每个子 agent 的 git worktree 隔离 |
| `task_ledger.rs` | 跨会话「现在在跑什么」 |
| `loop_guard.rs` | 重复读/重复搜也算循环：同一调用拿回同一观察 = 这一步没带来新信息（v3.0.6） |
| `plan_ledger/` | 计划账本：`model.rs` 数据模型、`plan.rs` 账本本体、`store.rs` 持久化与会话作用域 |
| `strategy.rs` | 连续失败后确定性换路——回合的死胡同账本（v3.0.6） |
| `app_server_bridge.rs` | 把 core 事件翻译成 `close-app-server` 线协议 |

### 4.2 模型接入

| 模块 | 职责 |
|---|---|
| `provider.rs` | Provider 抽象 + `MockProvider` |
| `provider_error.rs` | 三类 provider 失败 → 三句不同的下一步（不新增重试，v3.0.6） |
| `providers/mod.rs` | 协议选择（`ApiWire`）+ 统一构建入口 |
| `providers/anthropic.rs` | Anthropic Messages 原生 |
| `providers/gemini.rs` | Gemini 原生 |
| `providers/discovery.rs` | `/models` 自动发现 |
| `openai_provider/` | OpenAI 兼容 HTTP：`mod.rs` 配置/类型，`capabilities.rs` 能力与缓存，`errors.rs` 错误/重试分类，`request.rs` 请求构建，`provider.rs` Provider 实现，`stream.rs` SSE/流解析 |
| `thinking/` | `ThinkingWire` 方言表 + 强度档位 + budget 换算：`registry.rs` 方言/能力探测，`apply.rs` wire 应用与拒绝检测 |
| `vendors.rs` | 内置厂商注册表（id/域名/方言/窗口/视觉） |
| `vendor_presets.rs` | 用户 `[[vendors]]`：只能收窄、不能遮蔽内置 |
| `endpoint.rs` | 「这个 base URL 提供哪些模型」 |
| `probe.rs` | 端点能力探测（1 token），缓存；`CLOSE_DISABLE_PROBE=1` 关 |
| `capability.rs` | 端点能力实测而不是假设：工具 schema、单条消息多工具调用、真实窗口（v3.0.6） |
| `net.rs` | 出站网络策略与 client 构造 |
| `secrets.rs` | 提供商 Key 进操作系统钥匙串，**不落 config.toml** |

### 4.3 提示词与上下文

| 模块 | 职责 |
|---|---|
| `prompts.rs` | 压缩总结模板、max-steps、plan 提醒、`DONE_CONTRACT` |
| `prompt_pack.rs` | 每种 wire 的系统提示词契约 |
| `manual.rs` | 内嵌技术手册（`include_str!`），`{{TOOL_TABLE}}` 运行时渲染 |
| `tool_docs.rs` | 工具文档单一真相，从注册表生成 |
| `context_budget.rs` | 上下文预算与压力阈值（纯函数） |
| `context_manager.rs` | 提示词分段 token 记账：窗口去哪了 |
| `compact_policy.rs` | 压缩保留策略 |
| `history_reduction.rs` | 压缩降级阶梯 |
| `repo_map.rs` | 「文件 → 符号 → 依赖」紧凑地图 |
| `memory_store.rs` | 项目长期记忆 |
| `tokenizer.rs` | token 计数（内置词表，无外部依赖） |
| `output_truncate.rs` | 工具输出截断的唯一决策点 |
| `verdict.rs` | 终止标记文法（`[DONE]`/`[FAILED]`/`[BLOCKED]`） |
| `tool_text.rs` | 工具行文案的唯一表 |

### 4.4 安全与审批

| 模块 | 职责 |
|---|---|
| `approval.rs` | 审批卡：工具调用**原地等待** |
| `confirm.rs` | 一次高风险调用会触碰什么 |
| `intercept/` | `intercept` 策略：`judge.rs` 判定模型/缓存/超时，`gate.rs` block/smart/off 决策门 |
| `fallback.rs` | 审批判定超时后的**确定性回落表**（v3.0.6） |
| `safety/` | 风险分级 + 九类高风险表：`risk.rs` 分级与高风险判定，`paths.rs` 路径/命令语义，`readonly.rs` 只读 shell/sed 判定 |
| `exec_policy/` | 逐命令执行策略：`policy.rs` 规则/策略，`tokenize.rs` shell tokenizer 与包装器剥离，`risk.rs` 风险分级 |
| `permission_rules.rs` | 命令规则表 |
| `path_policy.rs` | 「这个路径危险吗」的唯一实现 |
| `sandbox/` | 工具写入与子进程能力层：`policy.rs` 模式/策略/边界，`shell_screen.rs` shell 筛选，`exec.rs` 执行/隔离/spawn 缓存 |
| `sandbox_seatbelt.rs` | macOS seatbelt profile 生成 |
| `ast_scan.rs` | Python AST 外泄扫描（`python_exec` 护栏） |
| `tool_gate.rs` | 同时运行的工具有一个总上限 |
| `tool_timeout.rs` | 单次调用的超时上限（与回合分开） |

### 4.5 落盘、撤销与定位

| 模块 | 职责 |
|---|---|
| `journal/` | 写前快照、删除进 trash、按会话回滚：`session.rs` 会话/脱敏/目录，`snapshot.rs` 快照与裁剪，`index.rs` 索引与 diff，`undo.rs` 撤销 |
| `paths.rs` | 所有文件位置的唯一决策点（config / data / journal / trash / db） |
| `runtime_locator.rs` | 随包可执行文件定位（python / close / close-mcp） |
| `platform.rs` | 平台能力注册表 |
| `util.rs` | 原子写、编码回退、markdown 转义 |
| `process_registry.rs` | 子进程登记，用于硬取消 |
| `unified_exec.rs` | 一次请求驱动、句柄化的子进程执行 |
| `launcher.rs` | `close` 的 PATH 启动器（首启安装） |

### 4.6 自进化与扩展

| 模块 | 职责 |
|---|---|
| `compiler.rs` | rustc 编译管理 + 诊断解析 |
| `dynamic_tool.rs` | 把编译产物 cdylib 加载成活工具 |
| `skill.rs` | 自进化工具的版本化缓存（blake3 键） |
| `skill_pack.rs` | 第三方 `SKILL.md` 包（含可选 `triggers`/`tags` frontmatter） |
| `skill_route.rs` | v4.1.0 技能自动路由：中英文触发匹配、`[skills]` 配置（hint/auto/off）、回合注入与一次轻提示 |
| `plugin_manifest.rs` | 插件清单（一个可安装单元） |
| `hooks.rs` | 用户脚本：观察或否决 agent 步骤 |
| `hooks_runtime.rs` | hook 何时触发、以什么顺序 |
| `verify.rs` | 编辑后的语法闸门 |
| `repair.rs` | 有界修复循环（测试失败时） |
| `update/` | 自更新：`manifest.rs` 清单/签名/semver，`state.rs` 客户端/状态/传输，`service.rs` 服务入口，`install.rs` 下载/解压/替换脚本 |

### 4.7 其余

| 模块 | 职责 |
|---|---|
| `config/` | 分层配置 + 热重载：`mod.rs` 类型/常量，`schema.rs` 各配置类型 impl，`defaults.rs` 默认值，`keys.rs` 密钥/预热，`windows.rs` 上下文窗口与方言解析，`loading.rs` 载入/保存（`thinking_wire_for_profile` 是方言唯一解析入口） |
| `event.rs` | 进程内 pub/sub 事件总线 |
| `categorize.rs` | 会话自动分类（纯函数） |
| `document.rs` | 附件文本抽取（PDF/DOCX/XLSX/PPTX/RTF） |
| `hardware.rs` | RAM/CPU/VRAM 探测 |
| `sounds.rs` | 合成提示音 |
| `workspace.rs` | 内嵌工作空间协议（`WorkspaceCall`/`WorkspaceView`），core 不依赖 UI |
| `advisor.rs` | 顾问模型：在 worker 卡住前二次复核 |
| `tool.rs` | `Tool` trait、`ToolRegistry`、`register_builtins` |
| `tool_search.rs` | 自然语言工具检索（描述想做什么，而不是背工具名） |
| `lib.rs` | 模块声明 + `CORE_VERSION` + 版本一致性测试 |

### 4.8 4.0 新增与补齐模块

| 模块 | 职责 |
|---|---|
| `compaction_engine/` | 压缩引擎：`config.rs` 阈值/策略解析，`session.rs` 会话/配对/checkpoint，`prune.rs` tool-result 裁剪与图像卸载，`engine.rs` 压缩引擎/摘要器，`errors.rs` 错误与取消令牌 |
| `token_meter.rs` | 回放感知的 token 计量 |
| `llm_retry.rs` | 模型请求重试策略（normal/always、Retry-After、退避抖动） |
| `loop_state.rs` / `loop_log.rs` | turn/step 状态机、loop 日志与 checkpoint store |
| `inbox.rs` | followup / steer / inject 收件箱与中断恢复快照 |
| `tool_scheduler.rs` / `tool_pipeline.rs` / `tool_ctx.rs` | 有界滚动并发工具池、guard/参数校验/并发安全声明、调用上下文 |
| `memory_tools.rs` | `memory_write` / `memory_search` / `memory_list` / `memory_delete` 工具 |
| `permissions.rs` | 权限预设、per-session ask/never、审批审计事件 |
| `project_trust.rs` | 项目信任矩阵（未信任项目降级 danger-full-access） |
| `sandbox_provider.rs` / `sandbox_policy.rs` / `sandbox_escalation.rs` / `sandbox_status.rs` | 三平台后端链选择与 fail-closed、每调用策略、一次性升级、状态输出 |
| `sandbox_seatbelt.rs` / `sandbox_landlock.rs` / `sandbox_windows.rs` / `sandbox_ssh.rs` | 各平台内核后端与 SSH 远程沙箱 |
| `credentials.rs` | `env:` / `keyring:` / `file:` 凭据引用与持久凭据存储 |
| `services.rs` | 服务注册表、可逆 effect、分层 profile / config HMR |
| `deliverables.rs` | `present` 交付物持久化与查询 |
| `document_kit/` / `office/` | 文档解析/生成/转换/渲染/重算与 Office 家族读写：`document_kit/` 含 `model/zip/parse/generate/render/formula`；`office/` 含 `ooxml/odf/convert` |
| `ecosystem.rs` / `external_agent.rs` / `hooks_compat.rs` | 外部子 agent（stream-json/app-server/acp/agent-sdk）、生态工具适配、settings-json / hooks-json 形状 hooks 兼容解析 |
| `integrations.rs` | 签名投递与集成校验 |
| `connect_test.rs` | 端点连通性测试（Test connection） |

### 4.9 子目录

| 路径 | 内容 |
|---|---|
| `close-core/src/tools/` | 48 个顶层 .rs（含 `mod.rs`），`spawn_agent/` 子目录 7 个文件；注册 84 个内置工具名；共享注册表另含 18 个主机面工具（模型可见 79），见 §5 |
| `close-core/src/providers/` | 四个协议文件（§4.2） |
| `close-core/tests/` | 契约测试，见 §12 |
| `close-core/prompts/` | 按 wire 拆的提示词资产（anthropic/openai/local） |
| `close-core/manual.md` | 注入系统提示词的手册模板 |
| `close-core/data/tool-text.json` | `tool_text` 的数据 |
| `close-core/examples/` | `show_idx.rs`（打印工具索引）、`gen_tool_text.rs` |

### 4.10 4.1.0 拆分后的模块目录

| 原单文件 | 拆为目录 | 职责子模块 |
|---|---|---|
| `agent` | `close-core/src/agent/` | `run_loop`、`builder`、`request`、`compaction`、`checkpoint`、`context`、`wire`、`evidence`、`config`、`prompt`、`permissions`、`tools`、`media`、`state`、`loop_guards`、测试 |
| `openai_provider` | `close-core/src/openai_provider/` | `capabilities`、`errors`、`request`、`provider`、`stream` |
| `config` | `close-core/src/config/` | `schema`、`defaults`、`keys`、`windows`、`loading` |
| `compaction_engine` | `close-core/src/compaction_engine/` | `config`、`session`、`prune`、`engine`、`errors` |
| `journal` | `close-core/src/journal/` | `session`、`snapshot`、`index`、`undo` |
| `document_kit` | `close-core/src/document_kit/` | `model`、`zip`、`parse`、`generate`、`render`、`formula` |
| `sandbox` | `close-core/src/sandbox/` | `policy`、`shell_screen`、`exec` |
| `update` | `close-core/src/update/` | `manifest`、`state`、`service`、`install` |
| `safety` | `close-core/src/safety/` | `paths`、`risk`、`readonly` |
| `thinking` | `close-core/src/thinking/` | `registry`、`apply` |
| `plan_ledger` | `close-core/src/plan_ledger/` | `model`、`plan`、`store` |
| `profile` | `close-core/src/profile/` | `bundles`、`compose`、`plugins`、`hmr` |
| `exec_policy` | `close-core/src/exec_policy/` | `policy`、`tokenize`、`risk` |
| `office` | `close-core/src/office/` | `ooxml`、`odf`、`convert` |
| `intercept` | `close-core/src/intercept/` | `judge`、`gate` |
| `close-core/src/tools/spawn_agent/` | `close-core/src/tools/spawn_agent/` | `context`、`isolation`、`pool`、`runner` |
| `close-gui/src/server.rs` | `close-gui/src/server/`（根文件仍在，`EMBEDDED_ASSETS` 与 `app_js_source` 留根） | `routing`、`assets`、`protocol`、`services`、`sessions`、`folders`、`settings`、`permissions`、`files`、`tools`、`providers`、`automation` |
| `close-cli/src/main.rs` | `close-cli/src/cli/`（根文件仍在，`main` 与 clap 类型留根） | `run`、`commands_ops`、`commands_session` |

## 5. 工具注册表（map-check 与 `BUILTIN_TOOL_NAMES` 对账）

一个文件一支工具，全部实现 `Tool` 并由 `register_builtins` 注册。新增工具 = 加文件 + 更新
`BUILTIN_TOOL_NAMES`；工具清单由 `tool_docs.rs` 从注册表生成，不要手写。

<!-- map:tool-surface exposed=61 hidden=23 aliased=4 retired=19 registered=84 host=18 visible=79 -->
注册 84 个内置名字；其中 61 个为内置模型可见（`MODEL_EXPOSED_TOOLS`），其余 23 个仍注册、仍可执行：4 个
（`edit_file`/`multi_edit`/`smart_read`/`smart_grep`）经 `TOOL_ALIASES` 重路由到暴露工具，
另外 19 个记在 `ALIAS_RETIRED` 里、按自己的实现跑（重路由会让答案错但不像错误，所以宁可不路由）。
其中 `read_media`（v4.0.2）是能力门控工具：仅当模型声明 video/audio 输入时由 Agent 注入 wire。
共享注册表（GUI/CLI/TUI 同一路径）再注册 18 个主机面工具（`HOST_SURFACE_TOOLS`：`recall`、
`memory_*`、`close_*`、`bg_*`、`lsp_bridge`、`mcp_bridge`、`fork_agent`、`delegate_external_agent`），
因此模型在共享注册表固定可见 79 个（`MODEL_VISIBLE_TOOLS_COUNT` = 61 + 18）。CLI 运行时
另有运行面门控（`tool_surface::CLI_HIDDEN_TOOLS`）：`present`、`generate_image`、`workspace_*` 等仅 GUI 可视化/画图/
面板工具有效的工具在 CLI 面对模型隐藏，GUI 面保留（`[tools] cli_gui_tools` 可覆盖）。
**收缩的是模型要推理的表面积，不是实现。** 这张表与 `BUILTIN_TOOL_NAMES` 由 `scripts/map-check.py` 对账，
`MODEL_EXPOSED_TOOLS` 与 `TOOL_ALIASES`/`ALIAS_RETIRED` 由 `close-core/tests/tool_surface_audit.rs` 与
`close-core/tests/v306_tool_surface.rs` 对账。上面那行 `<!-- map:tool-surface … -->` 里的五个数字由
`close-core/tests/tool_surface_audit.rs::the_atlas_states_the_real_tool_surface` 逐个核对（含 `host=18`、`visible=79`）——
改动 `MODEL_EXPOSED_TOOLS` / `TOOL_ALIASES` / `ALIAS_RETIRED` 而不同步这行，测试直接红。

**模型可见面全英文（v4.0.1）**：`close-core/prompts/*.md` 三份 wire 合同、`manual.md`、`tool_docs.rs`
生成的工具表 / 索引 / `tool_help` 回答、`run_code`/PTC、压缩与 plan 提示、审批/拒绝回给模型的文本、
Close 注入的协议/交接/复核提示一律是英文、无 CJK。每条工具描述的首句是一句完整英文句子
（≤96 字符，系统提示索引 / 表格 / wire 摘要保留完整首句；`tool_help` 的超额行整行省略并注明数量，
**绝不降级为只有工具名**）。由 `close-core/tests/model_surface_english.rs` 与
`close-gui/tests/model_surface_english.rs` 把关；用户界面 / CLI 的 i18n 文案
（`close-gui/web/i18n-core.js`、`close-cli/src/i18n.rs`、`close-core/data/tool-text.json`）不在此列。

<!-- map:tools -->
| 文件 | 注册的工具名 |
|---|---|
| apply_patch.rs | apply_patch |
| automation_tools.rs | schedule_create schedule_list schedule_view schedule_edit get_goal create_goal update_goal team_task_create team_task_list team_task_get team_task_update workflow ralph |
| ask_user.rs | ask_user |
| browser.rs | browser |
| calc.rs | calc |
| cargo_exec.rs | cargo_exec |
| categorize_session.rs | categorize_session |
| consult_advisor.rs | consult_advisor |
| context_window.rs | context_budget context_checkpoint new_context_window |
| delete_file.rs | delete_file |
| directory_tree.rs | directory_tree |
| document.rs | document_read document_create document_convert document_render document_recalculate |
| edit_file.rs | edit_file |
| fetch_page.rs | fetch_page |
| generate_image.rs | generate_image |
| git.rs | git_status git_diff git_restore |
| glob_files.rs | glob_files |
| grep_files.rs | grep_files find_symbol find_references |
| job_tools.rs | job_list job_output job_kill |
| json_query.rs | json_query |
| list_dir.rs | list_dir |
| multi_edit.rs | multi_edit |
| present.rs | present |
| ptc.rs | run_code |
| python_exec.rs | python_exec |
| read_file.rs | read_file |
| read_media.rs | read_media |
| run_shell.rs | run_shell |
| screenshot.rs | screenshot |
| self_evolve.rs | self_evolve |
| session_query.rs | session_search session_event_search session_trace session_event_trace session_event_read list_session list_workspace |
| show_image.rs | show_image |
| smart_apply.rs | smart_apply smart_read smart_grep |
| smart_context.rs | smart_context |
| smart_patch.rs | smart_patch |
| smart_test.rs | smart_test |
| spawn_agent/ | spawn_agent |
| terminal.rs | terminal_open terminal_send terminal_read terminal_signal terminal_close terminal_list |
| todo_write.rs | todo_write |
| tool_help.rs | tool_help |
| use_skill.rs | use_skill |
| view_task.rs | view_task |
| web_search.rs | web_search |
| workspace.rs | workspace_open workspace_act workspace_read |
| write_file.rs | write_file |
<!-- /map:tools -->

`file_session.rs` 不是工具：它是「先读后改」的每任务已读记录；`mcp_registry.rs` 只负责把 MCP 工具接进注册表；
`child_proc.rs` 是共享的子进程管道（进程组 + 非阻塞读），给每个起进程的工具用，本身不注册任何工具名。

## 6. close-gui — 本地服务 + 内嵌前端

### 6.1 服务端模块

| 模块 | 职责 |
|---|---|
| `boot.rs` | `start_server()`：起 axum、`spawn_runtime()` 起 worker 线程 |
| `server.rs` | axum 路由、`/api/*` 鉴权、`EMBEDDED_ASSETS` 资产登记 |
| `runtime.rs` | worker 循环：命令 → Agent → 事件广播；工具行落库 |
| `tool_surface.rs` | **共享工具面**：内置 + `recall` + Close ops + bridges + MCP/WASM + `bg_*`；GUI runtime、`close tools`、`close ask`、TUI 都调用同一处注册 |
| `automation.rs` | v3.1.2 自动化运行时接线：schedule worker、goal 续轮钩子、workflow 真实 host、bg_jobs sink、webhook executor |
| `state.rs` | 共享状态：广播、命令通道、快照、`ask_user` oneshot、`approval_by_call` |
| `db.rs` | SQLite + FTS5（会话/消息/计划/用量） |
| `events.rs` | SSE 事件协议（前端契约） |
| `dto.rs` | API 请求/响应 + Key 掩码 |
| `workspace.rs` | 内嵌工作空间**第二监听口**（独立 token）：文件/树/终端/工具桥 |
| `jobs.rs` | 后台任务 `bg_*` 与三种 runner |
| `export.rs` | 会话离线导出（json/md） |
| `failure.rs` | 「一次失败只有一个出口」 |
| `outcome_history.rs` | 终态属于 transcript |
| `items.rs` | Close (Beta) 的 items 与派发任务 |
| `close_ops.rs` | Close 本地编排器（Beta） |
| `quota.rs` | 数据目录预算与清理 |
| `logging.rs` | 文件日志与轮转 |
| `process_alive.rs` | 「这一行背后的进程还活着吗」：GUI 与 CLI 共用一个库，别把兄弟进程还在跑的任务标成 `lost`（v3.0.6） |
| `main.rs` | CLI 模式入口（可无头） |
| `eco_api.rs` | 本地插件市场 / 扩展管理与 MCP 管理 API |
| `session_log.rs` | append-only `session_events`、物化投影、checkpoint、replay/recover/fork |
| `session_provider.rs` | 会话查询 provider（SQLite + 事件日志） |
| `lib.rs` | 模块声明与共享 helper |

### 6.2 前端：五片 + 插件式模块

`close-gui/web/` 是纯 HTML/CSS/JS，无构建步骤、无 npm，整包编进二进制（改前端必须重编 Rust）。

**客户端主程序已从单个 14,871 行的文件拆成五片**，由 `index.html` 按固定顺序加载，
并由 `close-gui/tests/v300_frontend_split.rs` 钉住（每片 ≤4000 行、顺序不变、拼接总量不减）。

| 文件 | 归属 |
|---|---|
| `close-gui/web/app-core.js` | 第 1 片：状态、SSE 连接、通用工具函数 |
| `close-gui/web/app-chat.js` | 第 2 片：消息渲染、Markdown、思考块 |
| `close-gui/web/app-tools.js` | 第 3 片：工具卡、工具行、diff |
| `close-gui/web/app-sessions.js` | 第 4 片：会话列表、切换、搜索 |
| `close-gui/web/app-shell.js` | 第 5 片：外壳、设置面板、启动 |

| 文件 | 归属 |
|---|---|
| `close-gui/web/index.html` | 单页骨架 + 脚本顺序（顺序被测试钉住） |
| `close-gui/web/tool_card.js` | 实时/回放共用的工具卡构建器（单一 builder） |
| `close-gui/web/tool_text.js` | 工具行文案的前端表 |
| `close-gui/web/subagent_group.js` | 子 agent 分组卡 |
| `close-gui/web/todo-panel.js` | 待办浮层 |
| `close-gui/web/composer_state.js` | 输入框那一颗按钮的状态与点击语义（Send 还是 Stop），v3.0.6 |
| `close-gui/web/error_list.js` | 错误清单 |
| `close-gui/web/chart-block.js` | 内联图表 |
| `close-gui/web/canvas.js` | 画布 |
| `close-gui/web/side-chat.js` | 侧聊 |
| `close-gui/web/ws-tabs.js` | 工作空间标签几何 |
| `close-gui/web/workbench.js` | 工作台 |
| `close-gui/web/review.js` | 审阅视图 |
| `close-gui/web/sidebar-ia.js` | 侧栏信息架构 |
| `close-gui/web/close-rail.js` | Close 侧轨 |
| `close-gui/web/squircle.js` | 连续曲率圆角 |
| `close-gui/web/image-settings.js` | 图片设置 |
| `close-gui/web/boot-guard.js` | 启动看门狗（在主程序之前运行） |
| `close-gui/web/style.css` | 全部样式与动效 token |
| `close-gui/web/workspace.css` | 工作空间面板样式 |
| `close-gui/web/workspace.js` | 工作空间面板控制器、指针、iframe 引擎 |
| `close-gui/web/workspace_bridge.js` | 注入被预览页面的 postMessage 桥（禁止 eval/网络） |
| `close-gui/web/i18n-core.js` | en/zh 完整字典（1626 键，重复键由测试拒绝） |
| `close-gui/web/i18n-<code>.js` | 7 门 overlay（ja/ko/de/fr/es/pt/ru，每门 ≥16% 覆盖、缺失回退英文） |
| `close-gui/web/i18n-switch.js` | 设置页语言选择器绑定 |
| `close-gui/web/automation.js` | 自动化面板（schedule/goal/team/workflow/webhook） |
| `close-gui/web/session-log.js` | 会话日志 / 检查点 / 遥测抽屉（全部走 `sessionLog.*` 字典键） |
| `close-gui/web/loop-status.js` | loop 状态条 |
| `close-gui/web/services-panel.js` | Settings → Services 面板 |
| `close-gui/web/permission-panel.js` | Settings → Safety 权限预设与项目信任面板 |
| `close-gui/web/memory-panel.js` | Settings → Memory 面板 |
| `close-gui/web/mcp-panel.js` | 本地 MCP 管理抽屉（servers / per-tool toggle / resources） |
| `close-gui/web/extensions-panel.js` | 本地扩展 / 插件市场面板 |
| `close-gui/web/tool-parity.js` / `close-gui/web/tool-parity.css` | 工具对等面计数与样式 |
| `close-gui/web/web-standalone.js` | 浏览器模式徽章与 `window.CloseWeb` |
| `close-gui/web/command-palette.js` | Ctrl+K 命令面板 |
| `close-gui/web/wizard.js` | 首次启动向导 |
| `close-gui/web/ime_guard.js` | IME 组合态保护 |
| `close-gui/web/marked.min.js` | vendored，勿改 |
| `close-gui/web/hljs.common.min.js` / `.css` | vendored，勿改 |
| `close-gui/web/katex.min.js` / `.css` | vendored，勿改 |
| `close-gui/web/icons.svg` | 图标 sprite |

新增任何浏览器脚本/样式：`index.html` + `close-gui/src/server.rs` 的 `EMBEDDED_ASSETS`
+ `close-gui/tests/v105_static_assets.rs` 三处同时改，否则浏览器 401/404。

### 6.3 测试子目录

| 路径 | 内容 |
|---|---|
| `close-gui/web/tests/` | Node/浏览器测试（`tool_card.test.js`、`subagent_group.test.js`、`lifecycle_browser.js`） |
| `close-gui/tests/` | 集成测试，见 §12 |

## 7. close-app-server — 前后端共享协议

| 模块 | 职责 |
|---|---|
| `close-app-server/src/lib.rs` | 协议总述与兼容承诺（不换名、不删字段、不改含义） |
| `close-app-server/src/protocol.rs` | `PROTOCOL_VERSION`（当前 1.2）、`hello`/`hello_ack`、major 必须相等、1.2 的 `authenticate`/`ping`/`create_session`/`submit_turn`/`list_sessions` |
| `close-app-server/src/command.rs` | `ClientMessage`：`start_turn`/`cancel_turn`/`approve_tool`/`set_mode`/`shutdown` |
| `close-app-server/src/event.rs` | `ServerMessage`：`turn_started`/`turn_finished` + 每回合 `seq` |
| `close-app-server/src/server.rs` | 握手、派发、有序转发、背压、优雅关闭 |
| `close-app-server/src/transport/` | `line.rs` 与 `sse.rs` 两种传输 |
| `close-app-server/src/approval.rs` | 审批请求/响应的消息形状 |
| `close-app-server/src/capability.rs` | 能力声明 |

协议文档是 `docs/v3/PROTOCOL.md`：`close-app-server/tests/doc_coverage.rs` 会读它，
要求每个 `type` 与代码里的 `TAGS` 双向一致、每行「测试」列指向真实存在的函数。
**改协议不跑这个测试 = 文档与线协议分叉。**
注意口径：4.0.0 起 `scripts/package-source.sh` 把 `docs/v3/`（含 `PROTOCOL.md`）随源码包发布，
所以这条测试在解包后的源码树里同样成立；只有 docs/evidence 原始日志目录仍留在开发树。

## 8. 其余 crate

| crate | 关键文件 | 职责 |
|---|---|---|
| `close-cli/` | `src/main.rs`、`src/shared.rs`、`src/tui/app.rs`、`src/tui/commands.rs`、`src/tui/render.rs`、`src/tui/store.rs`、`src/tui/undo.rs`、`src/tui/panels.rs`、`src/tui/refs.rs`、`src/serve_cmd.rs`、`src/sdk_server.rs`、`src/acp_server.rs`、`src/web_cmd.rs`、`src/automation_cli.rs`、`src/eco.rs`、`src/parity.rs`、`src/i18n.rs`、`src/headless.rs`、`src/jsonrpc.rs`、`src/schema.rs`、`src/style.rs`、`src/tool_row.rs`、`src/log_sink.rs`、`src/term_probe.rs`、`src/app_client.rs` | `close` 子命令（44 可见 + 5 隐藏）+ 三栏 TUI（33 斜杠命令）；`shared.rs` 用共享工具面；`serve_cmd`/`sdk_server`/`acp_server`/`web_cmd` 是守护进程与协议入口；`i18n.rs` 九语言表；`tool_row.rs` 与 GUI 同句工具行 |
| `close-mcp/` | `src/client.rs`、`src/server.rs`、`src/jsonrpc.rs`、`src/namespace.rs`、`src/session.rs`、`src/protocol.rs`、`src/transport/`、`src/bin/close-mcp.rs` | MCP 双向；`bin` 里还有 mock（测试用） |
| `close-lsp/` | `src/lib.rs`、`src/bin/close-lsp-mock.rs` | LSP 客户端；`find_symbol`/`find_references` 的实现入口在 core 的 `grep_files.rs` |
| `close-plugins/` | `src/host.rs`、`src/manager.rs`、`src/sign.rs`、`src/tool.rs`、`src/bridges.rs` | wasmtime 宿主、能力闸控 host functions、ed25519 签名 |
| `close-abi/` | `src/lib.rs` | 插件 ABI v1：版本、导出、导入、semver 规则 |
| `close-microkernel/` | `src/kernel/`、`src/capability/`、`src/ipc/`、`src/scheduler/`、`src/syscall/`、`src/platform/` | L1：任务/能力/IPC/调度/syscall；能力位图被 `close-plugins` 真正消费 |
| `close-runtime/` | `src/bootstrap.rs`、`src/runtime.rs` | 装配内核 + 插件管理器 |
| `close-dist/` | `src/lib.rs` | 只有 `DIST_VERSION`；打包在 `scripts/` 与 `close-app/` |
| `close-app/` | `src/main.rs`、`src/lib.rs`、`build.rs`、`tauri.conf.json`、`capabilities/default.json` | Tauri 壳；加命令必须同时改 `build.rs` 与 `capabilities/` |
| `examples/hello_plugin/` | `src/lib.rs` | 最小 WASM 插件 |
| `tools/sfx/` | `src/main.rs` | portable zip → 自解压 exe（**不在 workspace**） |

## 9. build / scripts / docs / 验收

### 9.1 `build/`

| 文件 | 用途 |
|---|---|
| `build/targets.toml` | 目标矩阵（id / triple / runtime_dir / 平台配置） |
| `build/runtime-manifest.toml` | 随包非 Rust 资源清单；`source = "FILL-ME"` 未填则构建立刻停 |
| `build/runtime-lock/` | 每目标 url + sha256 + size |
| `build/neutral-allowlist.txt` | 中立源码包的白名单 |
| `build/harmonyos.md` | HarmonyOS 移植说明 |

### 9.2 `scripts/`

| 脚本 | 用途 |
|---|---|
| `scripts/fetch-runtime-resources.sh` / `scripts/fetch-runtime-resources.ps1` | 按 manifest 抓资源并校验 |
| `scripts/generate-runtime-lock.py` | 生成/固定 lock |
| `scripts/build-macos-dmg.sh` | 单架构 DMG |
| `scripts/build-macos-universal-dmg.sh` | 双架构合并 + 硬门槛（版本一致、lipo 失败即停） |
| `scripts/verify-macos-universal.py` | 架构验收（写 JSON 证据，不是一行日志） |
| `scripts/build-linux-packages.sh` | Linux 打包 |
| `scripts/build-windows-cross.sh` | Windows 交叉编译（需 clang-cl/lld-link） |
| `scripts/package-source.sh` | 中立源码 ZIP |
| `scripts/verify-source-package.py` | 源码包验收（单一顶层目录、无二进制/密钥/个人路径） |
| `scripts/release-manifest.py` | 发布清单 |
| `scripts/platform-audit.py` | 平台 API 的 cfg 守卫扫描（CI `static-gates` 跑） |
| `scripts/doc-claims.py` | 文档断言的取真：沙箱默认特性、随包载荷、payload 目录（CI `static-gates` 跑） |
| `scripts/brand-check.py` | 源文件里出现别家品牌名就红；白名单 `scripts/brand-allowlist.txt`（不在 CI 里，手动跑） |
| `scripts/check-pin.py` | 版本钉住规则；`--self-test` 是 CI 的一步 |
| `scripts/map-check.py` | **本文件的校验器**（§0） |
| `scripts/workflow-audit.py` | CI workflow 矩陣審計（YAML、action pin、引用路徑、README 覆蓋） |
| `scripts/local-only-audit.py` | 仅本地审计：用户可见面无云账号/同步/云专属厂商/远程扩展商店，无云 SDK 依赖 |
| `scripts/i18n-docs-check.py` | 雙語文檔配對與逐節一致性哈希（`--write` 刷新） |
| `scripts/smoke.py` | 冒烟 |
| `scripts/cdp.py` | CDP 探针 |
| `scripts/close-launcher.sh` | 启动器脚本 |
| `scripts/advisor-use.sh` | 顾问模型试用 |
| `scripts/qa/` | 逐轮探针（`r20_probe.py`、`r23_probe.py`、`r24_probe.py`…） |
| `scripts/tests/` | 脚本自身的单测（`test_doc_claims.py`、`test_gates_read_the_repo.py`——后者证明门禁只读 tracked 派生、不读机器状态） |
| `scripts/v119-ui-probe.py` 等 `v11*` | 历史 UI 探针，按版本名保留 |

### 9.3 `docs/`

| 路径 | 用途 |
|---|---|
| `docs/ARCHITECTURE.md` | 分层 L0–L4、各 crate 职责；**版本头有测试钉住** |
| `docs/WORKSPACE-PROTOCOL.md` | 工作空间协议 |
| `docs/SKILLS.md` | 技能包契约、frontmatter 扩展与 v4.1.0 自动路由/CLI/GUI 说明 |
| `docs/RELEASE-FORMAT.md` | 发布物格式 |
| `docs/DEPENDENCIES.md` | 依赖与数据边界 |
| `docs/PLATFORM-PORTS.md` | 平台边界 |
| `docs/USER_MANUAL.md` | 用户手册 |
| `docs/adr/` | 架构决策记录（改设计冲突先查） |
| `docs/v3/PROTOCOL.md` | App Server 协议（§7） |
| `docs/v3/HARDENING.md` | 加固记录 |
| `docs/v3/BUG-BACKLOG.md` | 缺陷账本 |
| `docs/v3/WIRE-MATRIX.md` | wire 对照矩阵 |
| `docs/v3/STATUS-18.md` | 第 18 轮状态账本 |
| `docs/v3/INSTALL.md` | 安装说明 |
| docs/evidence 原始日志目录（不随源码包发布） | **原始**证据日志。规则：没有脚本 + 未过滤日志，就不许写测得的数字 |
| `docs/v3/r20/`、`docs/v3/r24/`、`docs/v3/smoke/` | 逐轮截图与 `rows.json` |
| `docs/` 其余专题记录（随包：`docs/CLI-STYLE.md`、`docs/CAPABILITY-MATRIX.md`、`docs/CLI-LAUNCH-PLAN.md`；开发树另有 docs/UX-GAP、docs/WORKSPACE-1.0.*、docs/injection-verification-*、docs/scroll-*、docs/vendor-matrix-*、docs/samples、docs/verify 等历史留档） | 历史与专题记录，**不是当前契约**；与代码冲突时以代码为准 |

### 9.4 验收

| 路径 | 内容 |
|---|---|
| `tests/ui/run_acceptance.sh` | 真机验收入口（驱动 WKWebView，出 PNG） |
| `tests/ui/gen_steps.py` 等 | 验收步骤生成器 |
| `evals/` | 离线评测任务与 fixture |

## 10. 禁区（改动约束）

| 区域 | 为什么 |
|---|---|
| `~/.close-code/` 与 `CLOSE_CODE_HOME` 指向的真实目录 | 放用户 Key 与用户工具；测试必须用 `CLOSE_CODE_DATA_DIR` 隔离 |
| `close-app/resources/platforms/` 下的载荷 | 几百 MB 的下载产物，构建期生成 |
| `build/runtime-manifest.toml` 的**本地改动** | 是构建环境残留；不要提交、不要还原别人的 |
| 任何 `Cargo.toml` / `Cargo.lock` 的版本号字段 | 版本在合并后统一升 |
| 既有工具的签名与输出结构 | 不变量 I8（见 `docs/ARCHITECTURE.md`） |
| `close-gui/web/style.css` 的卡片/动效 token | 不变量 I5 |
| 测试文件 | 不变量 I7：不删、不 skip |
| docs/evidence 里别人的 `.log` | 证据不可覆盖；自己的日志用自己的文件名 |

## 11. 「我要改 X」速查

| 需求 | 动哪些文件 |
|---|---|
| 新增内置工具 | `close-core/src/tools/<name>.rs` + `close-core/src/tools/mod.rs`（`BUILTIN_TOOL_NAMES` + 决定它在不在 `MODEL_EXPOSED_TOOLS`；被隐藏就要在 `TOOL_ALIASES` 或 `ALIAS_RETIRED` 里落一个理由；能力表同一处加一行）+ 本文件 §5 |
| 改提示词 | `close-core/src/prompts.rs` / `close-core/manual.md`；**同时看 `verdict.rs`**，`close-core/tests/prompt_parity.rs` 会红 |
| 新增模型协议 | `close-core/src/providers/` 新文件 + `providers/mod.rs`；不要往 `openai_provider/` 里塞 |
| 新增内置厂商 | `close-core/src/vendors.rs`（一张表） |
| 用户自定义厂商 | 不改码，写 `[[vendors]]`；逻辑在 `vendor_presets.rs` |
| 新思考方言 | `close-core/src/thinking/mod.rs` 的 `ThinkingWire` + 档位表（`thinking/registry.rs`） |
| 新增浏览器脚本/样式 | §6.2 末尾的三处同改 |
| 改工作空间行为 | `close-gui/web/workspace.js` + `close-gui/web/workspace_bridge.js` + `close-gui/src/workspace.rs` + `close-core/src/workspace.rs` |
| 新增 HTTP 接口 | `close-gui/src/server.rs` + `close-gui/src/dto.rs` + 前端 `close-gui/web/app-core.js` 的 apiUrl |
| 新增 SSE 事件 | `close-gui/src/events.rs` → `close-gui/src/runtime.rs` → `close-gui/web/app-shell.js` 的 handleAgentEvent + 会话过滤名单 |
| 新增 App Server 消息 | `close-app-server/src/command.rs` / `close-app-server/src/event.rs` + `docs/v3/PROTOCOL.md` + `doc_coverage` |
| 加 Tauri 命令 | `close-app/build.rs` **和** `close-app/capabilities/default.json` 必须同时改 |
| 改会话存储 | `close-gui/src/db.rs`（写迁移）+ `close-gui/src/state.rs` |
| 后台任务 / `bg_*` | `close-gui/src/jobs.rs` + `close-gui/src/db.rs` + `close-gui/src/process_alive.rs`（归属判定）+ `close-core/src/process_registry.rs`（取消）；注册统一走 `close-gui/src/tool_surface.rs`，CLI/TUI 经 `close-cli/src/shared.rs` 共用 |
| 审批判定 | `close-core/src/approval.rs` + `confirm.rs` + `intercept/` + `fallback.rs`（超时回落表） |
| 改版本号 | 见 `docs/ARCHITECTURE.md` 的「Version」一节（唯一权威） |
| 加平台目标 | `build/targets.toml` + `build.sh`/`build.ps1` + `close-app/resources/platforms/<dir>/README.md` |

## 12. 测试即契约（改对应代码前先看这些）

| 测试 | 钉住什么 |
|---|---|
| `close-cli/tests/g07_tool_surface_parity.rs` | GUI runtime / CLI helper / `close tools` 三路工具集合同集，且包含 `bg_*` 与 `recall` |
| `close-cli/tests/g07_tui_commands.rs` | TUI 斜杠命令注册表、补全、帮助与未知命令提示，以及每个命令的真实后端 |
| `close-gui/tests/g07_shared_tool_surface.rs` | 共享工具面包含 `bg_*`/`recall`/Close/bridges 且工具可真实执行 |
| `close-core/tests/prompt_budget.rs` | 单轮固定 token 上限，且没有工具从提示词里消失 |
| `close-core/tests/v410_skill_routing.rs` | v4.1.0 技能目录/使用指令注入、中英文触发与 hint/auto/off、无匹配不打扰、跳过时一次轻提示（真实 Agent 回路） |
| `close-cli/tests/v410_skill_cli.rs` | `close skill list/show/match` 显示触发词与路由设置 |
| `close-gui/tests/v410_skill_api.rs` | `/api/skills` 返回技能包、触发词与 `[skills]` 路由配置 |
| `close-core/tests/model_surface_english.rs` | 模型可见面全英文（无 CJK）：84 个注册工具的描述与参数描述、提示词资产、内嵌手册、skill、压缩/plan 提示；渲染后的表格/索引/help 行保留完整首句 |
| `close-gui/tests/model_surface_english.rs` | 共享 79 工具面 + Close 协议/任务/交接/卡片/复核问题全英文，且每行带完整首句 |
| `close-core/tests/prompt_parity.rs` | 提示词文案与解析器逐字一致 |
| `close-core/tests/build_config.rs` | `build/targets.toml` + manifest + lock 三者一致 |
| `close-core/tests/tool_surface_audit.rs` | 每个工具空参都要给可操作报错；**并解析 `close-core/src/tools/mod.rs` 的能力表，断言「表里 exposed 列 == `MODEL_EXPOSED_TOOLS`」「exposed ∪ hidden == `BUILTIN_TOOL_NAMES`」**——地图与常量不能各自漂 |
| `close-core/tests/vendor_wire.rs` | 厂商行为表契约 |
| `close-core/tests/v306_approval_fallback.rs` | 审批超时走确定性回落表 |
| `close-core/tests/v306_*.rs` | v3.0.6 十项机制各一条契约：`loop_guard`、`plan_ledger`、`strategy`、`model_capability`、`tool_surface`、`search`、`patch_move`、`context_mechanisms`、`compaction_ledger`、`tokenizer_measure` |
| `close-core/tests/journal_isolation.rs` 等 3 个 | 强杀/崩溃后撤销仍可用；并发提交不互毁 |
| `close-core/tests/undo_after_restart.rs` | 重启不影响别的会话回滚 |
| `close-core/tests/r11_compaction.rs` | 压缩保留策略 |
| `close-core/tests/sandbox_cases.rs` | 沙箱判定 |
| `close-gui/tests/v105_static_assets.rs` | HTML 里每个本地 JS/CSS 都无凭证可取 |
| `close-gui/tests/v300_frontend_split.rs` | 五片的大小、顺序、总量与资产登记 |
| `close-gui/tests/v104_tool_ui_persistence.rs` | 工具行开始即落库、切会话不丢 |
| `close-gui/tests/v105_session_ownership.rs` | 发送时会话归属优先于全局活动会话 |
| `close-gui/tests/confirm_cancel.rs` | 审批/取消状态机 |
| `close-gui/tests/workspace_v108.rs` | 工作空间双源、CSP、预算 |
| `close-app-server/tests/doc_coverage.rs` | 协议文档与线协议双向一致 |
| `close-app-server/tests/wire_consistency.rs` | 线协议自洽 |
| `close-gui/web/tests/lifecycle_browser.js` | 真实浏览器：实时卡、幂等、跨会话隔离、回放保留 Markdown+思考块 |

## 13. 三个最容易重犯的坑

1. **资产漏登记** → `index.html` 引了文件、后端没登记 → 浏览器 401 → 工具卡全崩。
   只有 `EMBEDDED_ASSETS` 一张表，路由和免鉴权都从它派生。
2. **助手气泡是两层** `.msg > .bubble > .md-body`。插 `.md-body` 的兄弟节点要用 `body.parentNode`，
   否则回放抛 `NotFoundError` → 整块退化纯文本。
3. **单元测试全绿 ≠ UI 没坏**。上面两条都是测试通过、线上崩；真实浏览器验收必须留在门禁里。
