# CHANGELOG — 4.1.0

> 发布日期：2026-12-21。版本号在全树统一为 **4.1.0**（根 `Cargo.toml`、各 crate `Cargo.toml`、`Cargo.lock`、`CORE_VERSION`、`tauri.conf.json`、`runtime-manifest`、`runtime-lock/*.json`、SDK 清单、`COMMIT.txt` 与各 `HANDOFF.md`）。历史 `CHANGELOG-*.md` 保持原样，不重写。

4.1.0 是在 4.0.4（main @ `330cb25`）之上的架构与能力版本：把 `close-core` 的 16 个巨石文件拆成按职责划分的模块目录，同步拆分 `close-gui/src/server.rs` 与 `close-cli/src/main.rs`，并落地技能智能路由（中英文触发、hint/auto/off、跳过时一次轻提示、CLI/GUI 可见）。源码树继续保持中立、本地优先（无云账号 / 云登录 / OAuth / 云同步 / 云托管 / 云市场抓取，无 DeepSeek 专属适配）。

## 合并分支

| 分支 | 提交 | 合并提交 | 主题 |
|---|---|---|---|
| `v410-core-split` | `0674292` | `9a1e56e` | 纯重构：拆分 `close-core` 16 个巨石文件、`close-gui/src/server.rs`、`close-cli/src/main.rs`；刷新 AGENT_ATLAS / HANDOFF / ARCHITECTURE / 子系统文档与脚本口径；新增 10,000 行单文件红线守卫 |
| `v410-skill-intel` | `b1cdd5d` | `5c83d6a` | 技能智能路由：显式技能目录与"先 use_skill"指令、可选 `triggers`/`tags`、中英文匹配、`[skills]` hint/auto/off、跳过时一次轻提示、CLI `skill match` 与 GUI `/api/skills` |

## 架构拆分（`v410-core-split`）

- **`close-core` 模块目录**：原有 16 个单文件巨石按职责拆为模块目录，公开路径由各 `mod.rs` 重新导出（re-export），调用方无需改动：
  - `agent/`（原 16,533 行）：`run_loop.rs`（`run_from` 主循环）、`builder.rs`、`request.rs`、`prompt.rs`、`permissions.rs`、`tools.rs`、`media.rs`、`compaction.rs`、`checkpoint.rs`、`context.rs`、`wire.rs`、`evidence.rs`、`config.rs`、`state.rs`、`loop_guards.rs` 与测试模块；
  - `config/`（`mod.rs` / `schema.rs` / `defaults.rs` / `keys.rs` / `windows.rs` / `loading.rs`）；
  - `openai_provider/`（`mod.rs` / `capabilities.rs` / `errors.rs` / `request.rs` / `provider.rs` / `stream.rs`）；
  - `compaction_engine/`、`journal/`、`document_kit/`、`sandbox/`、`update/`、`safety/`、`thinking/`、`plan_ledger/`、`profile/`、`exec_policy/`、`office/`、`intercept/`、`tools/spawn_agent/`。
- **`close-gui`**：`src/server.rs`（原 11,143 行）拆到 `src/server/` 下的 `routing.rs` / `sessions.rs` / `settings.rs` / `providers.rs` / `automation.rs` / `tools.rs` / `files.rs` / `permissions.rs` / `protocol.rs` / `services.rs` / `assets.rs` / `folders.rs` 等模块，`server.rs` 仅保留共享类型与 re-export。
- **`close-cli`**：`src/main.rs`（原 5,325 行）拆出 `src/cli/run.rs`、`src/cli/commands_session.rs`、`src/cli/commands_ops.rs` 与测试模块。
- **红线守卫**：新增 `close-core/tests/core_split_layout.rs`——断言 16 个模块目录与 `mod.rs` 门面仍在、旧巨石文件没有回来，并遍历全仓自研源码（`.rs/.js/.ts/.tsx/.py/.css/.html/.md`）断言单文件 ≤ 10,000 行。
- **地图与文档**：`gen_handoff.py` 为拆分后的模块目录新增 HANDOFF 生成项；刷新 `AGENT_ATLAS.md`（新增 §4.10 拆分目录）、`docs/ARCHITECTURE.md`（Module layout 4.1.0 split）、`docs/subsystems/`、`scripts/doc-claims.py`、`scripts/local-only-audit.py`、`scripts/release-manifest.py`。

## 技能智能路由（`v410-skill-intel`）

- **系统提示词技能目录**（`close-core/src/skill_pack.rs`）：有已安装技能包时追加 `AVAILABLE SKILLS (use_skill)` 目录，明确要求模型"在任何匹配请求上，第一个动作必须调用 `use_skill(name)` 加载完整流程；摘要不是流程"；支持可选 frontmatter `triggers` / `tags`（逗号、`[a,b]`、YAML `- item` 三种写法），旧包无需改动即可解析；目录只渲染 ASCII 触发词，保持模型可见面全英文。
- **本地确定性路由**（新增 `close-core/src/skill_route.rs`）：按 name / description / when_to_use / triggers / tags 对当前用户请求打分（英文词边界 + 中文子串 + 小型双语别名表），支持 `hint`（注入一条提示，让模型自己 `use_skill`）、`auto`（直接注入技能正文，受 `auto_load_max_chars` 限制）、`off`（关闭）；无匹配或关闭时不增加任何字节。
- **`[skills]` 配置**（`close-core/src/config/`）：`enabled` / `mode` / `threshold` / `max_matches` / `remind_on_skip` / `auto_load_max_chars`，所有字段有默认值，旧 `config.toml` 无需迁移；`Config::merge` 不会用默认层覆盖基层的 `[skills]`。
- **Agent 回路接线**（`close-core/src/agent/`）：`AgentConfig.skill_route` 由 `apply_config` 映射；`run_from` 在首步之前按最后一条用户消息规划本回合技能上下文并注入；工具批次结束后，若匹配到技能但模型先调用了其他工具且尚未 `use_skill`，追加**一次**轻提示（不循环、auto 模式不提示）。
- **`use_skill` 工具**（`close-core/src/tools/use_skill.rs`）：描述改为"在规划或行动之前加载匹配技能的完整流程；匹配触发词（中英文）或用户点名技能时先调用"，未知名称/列表回答带 `when_to_use` 与 ASCII 触发词。
- **CLI**：`close skill list` 显示 `use when` / `triggers` / `tags` 与当前路由模式；`close skill show <name>` 在正文前显示路由元数据；新增 `close skill match <text...>` 打印命中的技能、分值与原因。
- **GUI**：新增 `GET /api/skills[?cwd=]` 返回已安装技能包（bundled / project / installed 来源）、路由元数据与当前 `[skills]` 设置；Settings → Services 新增 Skills 卡片，中英双语 i18n。
- **随包技能**：`skills/office/SKILL.md` 与 `skills/code-review/SKILL.md` 增加 `when_to_use` / `triggers` / `tags`；`docs/SKILLS.md`、`config.example.toml`、`README.md`、`skills/README.md` 同步。

## 合并冲突解决

`v410-skill-intel` 基于拆分前的 `agent.rs` / `config.rs` / `server.rs` / `main.rs`，合并时按拆分后的模块结构逐项落位，没有丢失任何 skill 功能或测试：

| skill 分支原文件 | 落位到拆分后的模块 |
|---|---|
| `close-core/src/agent.rs` | `agent/mod.rs`（`AgentConfig.skill_route` 字段）、`agent/config.rs`（`apply_config` 映射与 `Default`）、`agent/run_loop.rs`（`run_from` 路由上下文 + 工具批次后一次轻提示） |
| `close-core/src/config.rs` | `config/mod.rs`（`KNOWN_TOP_LEVEL_KEYS` 与 `Config.skills`）、`config/schema.rs`（`Default`）、`config/keys.rs`（`merge`） |
| `close-gui/src/server.rs` | `server/tools.rs`（`api_skills_list`）、`server/routing.rs`（`/api/skills` 路由）、`server.rs`（导入） |
| `close-cli/src/main.rs` | `main.rs`（`SkillAction::Match` 定义）、`cli/commands_session.rs`（`cmd_skill` 列表/显示/匹配实现） |
| `AGENT_ATLAS.md` / `close-core/HANDOFF.md` | 保留拆分后的模块目录描述并合入 skill 分支的 `skill_route.rs`、触发词、CLI/GUI 测试与文档条目；`gen_handoff.py` 模板同步，重新生成后不丢失 |

## 提示词预算与快照

- **基线实测（`330cb25`，隔离 `CLOSE_CODE_HOME` / `CLOSE_CODE_DATA_DIR` / `CLOSE_CODE_KEYRING=memory`）**：`prompt_budget` 系统提示词 18,697 字符、REAL 19,077 字符（上限 19,000 / 20,500，均通过）；`v110_prompt_pack` 7/7 通过（无预算超限、无快照漂移）。分支报告中“基线已有”的 ~20,178 / ~17,211 超限与哈希漂移在隔离环境下未能复现，属于未隔离用户配置目录或不同工作树状态的测量口径。
- **合并树初测（同一隔离口径）**：`prompt_budget` 系统提示词 18,937 字符、REAL 19,317 字符（仍在 19,000 / 20,500 内）；`v110_prompt_pack` 的 openai wire 组装提示词 15,995 字符 > 15,800 上限，且快照哈希因技能目录文案、office 技能触发词与 4.1.0 版本串变化需要重录。
- **处理方式**：**不放宽预算断言、不删除或 ignore 任何测试**；压缩共享提示词文案（保持完整英文句子、全部必需指令与完整技能目录、保留 `no click-to-enlarge overlay` 等既有契约句），最终 `prompt_budget` 系统提示词 18,710 字符、REAL 19,090 字符；`v110_prompt_pack` 全部三条 wire 均低于 15,800 字符；按既有规则重录 3 个快照哈希（openai `0x2284_a83c_ca1d_fe19` / anthropic `0x5482_6bc4_bf18_08cb` / local `0x441d_1872_bb64_2a49`）；`model_surface_english` 保持全绿。

## 回归测试

- `close-core/tests/core_split_layout.rs`（2 个）：16 个拆分模块目录与门面存在、旧巨石文件不回归；全仓自研源码单文件 ≤ 10,000 行。
- `close-core/tests/v410_skill_routing.rs`（5 个）：真实 Agent 回路的技能目录与"先 use_skill"指令、中英文触发、hint/auto/off、无匹配不打扰、跳过时一次轻提示；`[skills]` 配置映射与旧配置兼容。
- `close-cli/tests/v410_skill_cli.rs`（1 个）：`close skill list/show/match/validate` 显示触发词与路由设置。
- `close-gui/tests/v410_skill_api.rs`（2 个）：`/api/skills` 返回技能包/触发词/路由设置；Services 面板与 en/zh i18n 键完整。
- `close-core/src/skill_route.rs` 内置 9 个单测、`skill_pack.rs` 与 `use_skill.rs` 新增解析/目录/错误提示单测。

## 版本元数据与文档

- 全域版本迁移到 4.1.0：根 `Cargo.toml` 与各成员 crate `Cargo.toml`、`Cargo.lock`、`close-core/src/lib.rs` 的 `CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、`sdk/python/pyproject.toml`、`sdk/ts/package.json`、`COMMIT.txt`。
- 同步更新 `AGENT_ATLAS.md`、`AI_HANDOFF.md`、`docs/ARCHITECTURE.md`、`docs/README.md`、`docs/USER_MANUAL.md`、`docs/CAPABILITY-MATRIX.md`、`docs/v3/INSTALL.md`、`README.md` 与 `gen_handoff.py` 模板，并用 `python3 gen_handoff.py --write` 重新生成 85 份 HANDOFF。
- 新增本文件 `docs/CHANGELOG-4.1.0.md`；未改动历史 `docs/CHANGELOG-4.0.*.md` 与 `docs/evidence/`。

## 已知限制

- 4.0.0–4.0.4 的已知限制保持不变（见 [CHANGELOG-4.0.4.md](./CHANGELOG-4.0.4.md#已知限制) 等历史文件）。
- Close 模式本版继续保持 Beta。
- 技能自动路由是本地确定性匹配（词边界/子串/别名表），不做语义向量检索；中文触发依赖包声明的中文触发词或内置双语别名表。
- 历史 `docs/evidence/` 下的日志与旧 `CHANGELOG-*.md` 是历史记录，保留旧版本字样，不随本次升版改写。
