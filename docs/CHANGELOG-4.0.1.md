# CHANGELOG — 4.0.1

> 发布日期：2026-12-16。版本号在全树统一为 **4.0.1**（根 `Cargo.toml`、`CORE_VERSION`、`tauri.conf.json`、`runtime-manifest`、`runtime-lock/*.json`、`Cargo.lock` 的 close-* 包与各 `HANDOFF.md`）。历史 `CHANGELOG-*.md` 保持原样，不重写。

4.0.1 是在 4.0.0（main/v400-integrate @ `3c9b33c`）之上的细节打磨版本，合并两条修复分支，源码树继续保持中立、本地优先（无云账号 / 云登录 / OAuth / 云同步 / 云托管 / 云市场抓取）。

## 合并分支

| 分支 | 提交 | 主题 |
|---|---|---|
| `fix-401-model-english` | `496795f` | 模型可见面全英化，工具描述保留完整首句 |
| `fix-401-ui-polish` | `ccbd2d2` | 界面细节打磨：版本元数据入侧栏、统一面板 token、错误 toast 与失败态修正 |

## 模型可见面全英与工具描述保护

- **模型可见面全英**：`close-core/prompts/{anthropic,openai,local}.md` 三份 wire 合同、`manual.md`、全部内置 / 宿主工具描述与参数描述、`run_code`/PTC、压缩 / plan / 审批 / 拒绝消息、Close 协议与交接 / 复核 / 卡片文本全部改为自然英文；模型可见面不含 CJK。用户界面与 CLI 的 i18n（`i18n-core.js`、`close-cli/src/i18n.rs` 与工具行本地化）保持不变。
- **工具描述不再被截断成残句或只剩工具名**：`tool_docs` 的 `first_sentence` 支持小写开头句；`wire_summary` / `label` / `render_index` 不再按字符数把描述截成残句；`help_index` 超出 6500 字符时整行省略并注明数量，而不是把尾部降级为只有工具名；`tool_search` 命中行保留完整首句，让模型始终知道每个工具是什么。
- **精简与预算**：精简 30 余个内置 / 宿主工具的核心首句（均 ≤96 字符完整英文句），系统提示、wire 与 REAL 预算仍满足原上限（未放宽断言）。
- **测试**：新增 `close-core/tests/model_surface_english.rs` 与 `close-gui/tests/model_surface_english.rs`，覆盖 83 个注册 / 78 个可见工具、参数描述、提示词资产、内嵌手册、skill、压缩 / plan 提示，并断言表格 / 索引 / `tool_help` 每行都带完整首句；同步重录 `v110_prompt_pack` 快照哈希与受影响断言；串行化 `v32_permissions` 中共享会话策略表的两个测试（不改断言），消除并行竞态。

## 界面细节打磨

- **版本元数据迁移入侧栏**：删除 `web-standalone.js` 注入的固定定位胶囊（原右下角「Desktop/Web · vX.Y.Z」会遮挡 AI 生成内容声明，且硬编码深色与圆角不符合设计语言）；版本与本地后端状态迁入侧栏页脚 `#close-web-badge.app-meta`，桌面模式显示 `vX.Y.Z`、Web 模式显示 `Web · vX.Y.Z`，离线 / 异常用圆点与文案提示；样式全部使用既有设计 token，自动跟随浅色 / 深色 / 跟随系统主题；窄窗侧栏收起时元数据一并隐藏，Help 仍可查看版本。
- **面板与查看器统一 token**：扩展面板、MCP 面板、自动化面板、待办浮动面板、loop 状态胶囊、会话日志、服务面板、文件预览 / diff 查看器的硬编码颜色、圆角与阴影统一到既有 `--paper/--ink/--muted/--edge/--line/--accent` 与 `--r-card/--r-ctl/--r-pill/--r-sheet` 等 token；深色主题下自动化主按钮恢复 accent 填充；补全工作区深色覆盖。
- **错误 toast 与失败态修正**：`showError` 由常驻改为 6 秒自动消失，toast 增加独立消息容器与可见关闭按钮；审批卡打开时 toast 移至顶栏下方右侧，避免遮住审批按钮与 AI 声明。修复模型 provider 失败回合在顶栏状态胶囊误显示 `cancelled` 的问题：`app_server_bridge` 将 `Terminal::Failed` 映射为 `TurnEndReason::Error`，前端规范化为 `failed` 并按 UI 语言显示（中文「失败」/ 英文 `failed`），与 `/api/state` 一致。
- **窄窗**：跨 880px 断点从宽变窄时 `syncSidebar()` 收起侧栏抽屉，避免残留抽屉压住输入框 / 审批卡；800 / 640 宽度无横向溢出。
- **测试**：更新 `v320_web_standalone_js`（Boa 下验证侧栏元数据槽位、Web/Desktop 文案、离线态、无 fixed 样式）、`v133_style_contract`（in-flow 元数据、toast 关闭 / 避让 / 窄窗、查看器 token、注入面板无旧硬编码颜色）、`v400_qa_defects`（F6 错误 toast、F7 状态胶囊双语与协议映射、F8 侧栏跨断点收起）、`v118_squircle_keeps_the_card_surface`（查看器仍提供不透明背景与边框）。

## 版本元数据与文档

- 全域版本迁移到 4.0.1：根 `Cargo.toml`、各 crate `Cargo.toml`、`Cargo.lock`、`close-core/src/lib.rs` 的 `CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、`sdk/python/pyproject.toml`、`sdk/ts/package.json`、`COMMIT.txt`。
- 同步更新 `AGENT_ATLAS.md`、`AI_HANDOFF.md`、`docs/ARCHITECTURE.md`、`docs/v3/INSTALL.md`、`docs/README.md`、`README.md`、`gen_handoff.py` 模板，并用 `python3 gen_handoff.py --write` 重新生成 HANDOFF 文档；新增本文件 `docs/CHANGELOG-4.0.1.md`。
- 未改动历史 `docs/CHANGELOG-4.0.0.md` 与 `docs/evidence/`。

## 已知限制

- 4.0.0 的已知限制保持不变（见 [CHANGELOG-4.0.0.md](./CHANGELOG-4.0.0.md#已知限制)）：自动化时区 / RRULE 为有界子集；Workflow 为声明式 JSON DAG；Webhook secret 明文存于本地数据目录；外部子 agent 需本机安装对应 CLI；`run_code` 每次调用独立 JS Context；`close-core update_contract::the_helper_performs_a_real_swap_and_reports_healthy` 为已知环境性 boot-timeout；叠加语言为真实翻译切片并回退英文。
- 历史 `docs/evidence/` 下的日志与旧 `CHANGELOG-*.md` 是历史记录，保留旧版本字样，不随本次升版改写。
