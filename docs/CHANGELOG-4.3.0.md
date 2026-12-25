# Close Agent 4.3.0

4.3.0 是一轮跨后端、前端、CLI 与文档的综合修复版本：修掉 GUI 弹窗授权“同意后仍显示未执行/参数不可用”的根因，给 Close (Beta) 加入统一暂停并让任务表始终可打开，补上 CLI/TUI 的模型思考显示与 GUI 思考块的 Markdown 渲染，在 CLI 模式对模型隐藏仅 GUI 有用的可视化/画图/面板工具，并按 2026-12-24 的文档要求完成去 AI 味与 Cognition Assembly 版权署名。本版不引入云端能力、账号登录、平台限定依赖；源码树保持平台中立。交付仍为 DMG（不再压 DMG ZIP）＋中立源码包 ZIP＋安装说明＋CHANGELOG＋REVIEW-PROMPT。

## 1. GUI 弹窗授权 bug（同意后仍提示“这次调用未执行 / 参数不可用”）

**根因**：`run_shell` 的沙箱升级审批（`sandbox_permissions=danger-full-access` + `justification`）在工具内部构造 `ApprovalView` 时把 `tool_call_id` 写死为空串、`args_json` 只放 `{sandbox_permissions, justification}`、`preview` 为空。GUI 收到 `ApprovalRequested` 后按 `tool_call_id` 找不到已经持久化的真实工具行，于是新建一张“影子”工具卡：没有 `command` → 渲染成“参数不可用”；批准后真实工具用自己的 call id 继续执行并完成，但影子卡永远不会收到完成事件，审批说明“这次调用尚未执行；你的选择只对这一次有效”留在屏幕上，用户看到的就是“同意了却说未执行”。另外审批参数此前按字符硬截断 JSON（`take(4_000)`），长参数会变成不可解析的 JSON，同样显示“参数不可用”，且 `mark_tool_awaiting_approval` 会用截断后的参数覆盖持久化行。

**修复**：

- `sandbox_policy::CallContext` 增加 `call_id` / `args_json`，顶层工具执行与 `run_code` 嵌套调用安装时都带入真实调用 id 与完整参数；`ask_sandbox_escalation` 用它们构造审批卡片（真实 `tool_call_id`、完整命令参数、按实际命令计算的 preview、审计 `approval/asked` 的 `call_id`）。
- `approval::bounded_args_json`：超过上限的参数先解析再裁剪字符串值，始终返回**有效 JSON**；拦截门、guard ask、嵌套调用、自动化审批与应用内沙箱升级统一改用它，替代会截断出坏 JSON 的 `chars().take(4000)`。
- 拒绝路径同样绑定真实 call id；既有“拒绝/允许本次/超时/取消/重启失效”路径回归全部通过。
- 回归：`close-gui/tests/confirm_cancel.rs` 新增 `sandbox_escalation_approval_binds_to_the_real_call_and_executes`（真实 GUI 后端 + mock 模型触发 `run_shell` 升级审批 → 校验审批事件的 `tool_call_id`/完整参数与已持久化行一致 → POST /api/approve 同意 → 断言命令真的写出文件、同一 call id 以 ok 完成、持久化行保留真实参数）与 `sandbox_escalation_deny_keeps_the_call_id_and_does_not_run`（拒绝不执行且同一 call id 收尾）。

## 2. Close (Beta) 统一暂停 + 任务表可打开

- **统一暂停后端**：`items::stop_all_tasks` 在一个事务里把某事项的全部已派发任务（queued / running / needs_you）置为 stopped，保留/追加“Stopped by the user (stop all)”说明，写一条简报并重算事项状态；planned 行未派发保持不动。`POST /api/items/{id}/stop-all` 调用它并对每个被停止的 session 发送 `CancelSession`；`CancelSession` 现在还会丢弃该会话的排队消息（`drop_steers_for_session`），无运行中 turn 时由 `settle_task` 把排队任务结算为 stopped 并回写 Close 对话。
- **主控 agent 可停全部**：共享工具面新增第 18 个主机面工具 `close_stop`（`HOST_SURFACE_TOOLS` 17→18，`MODEL_VISIBLE_TOOLS_COUNT` 78→79），Close 提示词要求用户要求停止/暂停全部任务时调用它一次并如实汇报；它复用 `stop_all_tasks` 并取消每个 worker 会话。
- **CLI**：`close item stop-all <id> [--json]`；应用在运行时走同一 HTTP 端点，应用未运行时直接结算数据库行并说明无运行时可取消。
- **前端**：顶部栏新增 `close-rail-toggle`（“任务表 / Tasks”，8 种语言），客户可随时打开/收起 Close 任务表（此前 Hide 后只能刷新页面）；Close 会话即使尚未生成计划也显示空态任务表；停止全部按钮改调统一端点（旧后端回退逐任务取消）。
- 回归：`close-gui/tests/v430_close_pause.rs`（条目级停止/幂等/planned 保留、真实路由端点 3 会话取消与报告、DOM/JS/多语言入口）、`close-cli/tests/v430_cli_surface_stop.rs`（真实二进制 `item stop-all` 无应用结算）。

## 3. CLI 显示模型思考内容

- **TUI**：worker 补上 `.with_reflection` 回调，向 UI 发送新的 `AgentEvent::ReasoningDelta`；`App` 独立累计 `reasoning`（与答案流分离），转录区在答案上方以 dim 色 “Thinking” 标题 + `∴ ` 前缀块实时流式显示；新回合/切会话时清空。
- **headless / close ask**：`close ask --json` 既有 `reasoning_delta` 事件保留；非 JSON 文本输出在 `Answer:` 之前打印 `Thinking:` 段落（与答案分隔），SDK（`reasoning/delta`）与 ACP（`agent_thought_chunk`）映射保持。
- 模型可见提示词/描述仍全英文。回归：TUI `reasoning_deltas_accumulate_separately_from_the_answer` 与 `reasoning_streams_in_a_distinct_block_above_the_answer`（真实 ratatui TestBackend 渲染，断言思考在答案上方且带独立前缀）。

## 4. GUI 思考内容 Markdown 渲染

- 思考块（`.ref-think`）此前流式只追加纯文本、展开只做 `textContent = dataset.full`，模型在思考里输出的 `**粗体**`、行内代码、列表、代码块显示为原始符号。
- 现在 `app-chat.js` 统一用 `renderThinkMarkdown` 经与正文相同的 `renderMarkdown` + sanitize + 高亮/增强链路渲染到内部 `.ref-think-body`：流式展开按节流整块重渲染、`streamTyperFlush` 收尾渲染、折叠保留完整文本、再次展开渲染 Markdown；历史回放与降级路径同样渲染；点击 Markdown 内交互元素不会误触发折叠。`style.css` 把展开态改为 `white-space: normal` 并补齐思考块内的 Markdown 样式（沿用现有主题变量，保持折叠一行 ellipsis 与滚动上限）。
- 回归：`close-gui/web/tests/think_markdown.test.js` 5 项（流式渲染、折叠/展开、历史回放、`<script>`/`onerror`/`javascript:` sanitize、样式契约），以及既有 27 项 stream/collapse Rust 套件与 `v306_web_node_suites`。

## 5. CLI 模式隐藏 GUI 可视化/画图类工具

- 新增 `close_core::tool_surface`：`RunSurface::{Gui,Cli}`、配置覆盖 `GuiToolsOverride::{Auto,Show,Hide}` 与 `CLI_HIDDEN_TOOLS`（`present`、`generate_image`、`show_image`、`workspace_open`、`workspace_act`、`workspace_read`、`screenshot`）。CLI 二进制入口声明 `Cli`，GUI 入口声明 `Gui`；`ToolRegistry::specs()`、`tool_docs`（提示词索引、`tool_help` 索引/搜索、隐藏语料）、`searchable_tools` 与无注册表回退索引统一过滤。工具仍注册、旧会话按名调用仍可执行；文件/终端/搜索等通用工具不受影响。
- 配置覆盖优先：`[tools] cli_gui_tools = "auto" | "show" | "hide"`（默认 auto：GUI 可见、CLI 隐藏；show 强制 CLI 也可见；hide 在 GUI 也隐藏；未知值回落 auto）。`close tools` 列出前先应用配置。
- 回归：`close-core/tests/v430_tool_surface_gate.rs`（CLI 隐藏/通用保留/提示词与 tool_help 不含/配置覆盖双向）、`close-cli/tests/v430_cli_surface_stop.rs`（真实 `close tools` 输出默认隐藏、`cli_gui_tools="show"` 恢复）、`g07_tool_surface_parity` 更新为 GUI 面 = CLI 面 + GUI-only 工具。

## 6. 文档去 AI 味与 Cognition Assembly 版权署名

- 删除 AI 定向入口文档 `AI-ENTRY.md`、`AGENT_READ.md`、`AGENTS.md`（产品运行期读取用户工作区 `AGENTS.md` 的代码保持不变）；同步 `scripts/package-source.sh` 必需清单、`scripts/doc-claims.py`、README 链接、18 份目录 README 的上层导航/硬约束指向。
- 保留项目地图 `AGENT_ATLAS.md` 及全部机器校验标记，改写开头/§0/§1/§5/§10/§11 的对 AI 口径为中性项目地图说明；硬不变量迁入 `docs/ARCHITECTURE.md`。
- 清理 `docs/README.md`、`docs/RELEASE-FORMAT.md`、`docs/v3/INSTALL.md` 等随包文档的 AI 定向/脚手架用语；`docs/交付说明-3.0.6.md` 不再随源码包发布；`close-core/src/tools/HANDOFF.md` 因 `include_str!` 依赖保留并中性化；80+ 份 `HANDOFF.md` 与 `gen_handoff.py` 等不随包 AI 交接材料清理；历史 CHANGELOG 不改。
- 版权：README 显著位置声明 `Copyright (c) 2026 Cognition Assembly`（保留 MIT OR Apache-2.0 双许可）；`LICENSE`、`LICENSE-MIT`、`LICENSE-APACHE`、`Cargo.toml` authors、`close-app/licenses/EULA.rtf`、`close-app/tauri.conf.json` bundle copyright 统一为 Cognition Assembly。提交作者与交付文档署名同为 Cognition Assembly。
- 随包文档复核（2026-12-24，只改文档）：`benchmarks/AGENTS.md` 更名为 `benchmarks/AUTHORING.md` 并同步 `benchmarks/README.md`/`.zh.md` 与 i18n 记录；旧版 `docs/交付说明-3.0.6.md` 归档到 `archive/handoff/交付说明-Close-Agent-3.0.6.md`（关闭对应打包排除项，源码包内不再存在该文件）；`COMMIT.txt` 去掉 handoff 口径与指向已排除文件的指引；清理 `docs/README.md`、`docs/CAPABILITY-MATRIX.md`、`docs/ARCHITECTURE.md` 的 UI 密度段、`docs/v3/STATUS-18.md`、`scripts/qa/README.md`、`evals/scenarios/README.md`、`build/README.md` 的残留脚手架/内部过程口吻；`AGENT_ATLAS.md` 一处主机面工具计数同步为 18/79（项目地图标记与路径全部未动）。
- 门禁同步后 doc-claims / map-check / local-only-audit / i18n-docs-check / workflow-audit / brand-check / runtime-lock verify / check-pin / scripts/tests 全部 0 不符。

## 7. 版本与元数据

- 全域版本 4.3.0：根与成员 `Cargo.toml`、`Cargo.lock`、`CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、SDK 清单、`COMMIT.txt`、`AGENT_ATLAS.md`、`docs/ARCHITECTURE.md`、`docs/README.md`、`README.md`。
- `v110_prompt_pack` 快照仅因提示词头部版本串 4.2.2 → 4.3.0 移动，按既有规则在隔离环境重录三组哈希，未放宽断言或预算。

## 8. 验证与交付（最终数字见交付目录 logs/ 与 SHA256SUMS.txt）

- 全量 `cargo test --workspace --no-fail-fast -- --test-threads=1`（隔离 `CLOSE_CODE_HOME` / `CLOSE_CODE_DATA_DIR` / `CLOSE_CODE_KEYRING=memory`）：**367 个测试块，5617 passed / 0 failed / 6 ignored**；前端 node 测试 37/37 通过。
- 静态门禁：platform-audit、doc-claims、map-check、local-only-audit、i18n-docs-check、workflow-audit、brand-check、generate-runtime-lock --verify、check-pin、scripts/tests（91 项）全部 0 不符；自研源码单文件 ≤10000 行；源码包 `verify-source-package.py` PASS。
- 交付：DMG（不生成 DMG ZIP）、中立源码包 ZIP、安装说明、CHANGELOG、REVIEW-PROMPT；交付目录 `~/Desktop/开发/Close-Agent-4.3.0-交付/`。
- 信任配置：当前工作区 `~/Desktop/文档` 已加入 `~/.close-code/project-trust.json` 的 trusted（仅新增这一项，其余配置未动）。
