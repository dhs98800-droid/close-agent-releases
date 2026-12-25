# CHANGELOG — 4.0.4

> 发布日期：2026-12-20。版本号在全树统一为 **4.0.4**（根 `Cargo.toml`、`CORE_VERSION`、`tauri.conf.json`、`runtime-manifest`、`runtime-lock/*.json`、`Cargo.lock` 的 close-* 包、SDK 清单与各 `HANDOFF.md`）。历史 `CHANGELOG-*.md` 保持原样，不重写。

4.0.4 是在 4.0.3（main @ `70c88a8`）之上的小版本，合并 `v404-cli-max-tokens`（`71a492d`，合并提交 `31c228f`）。源码树继续保持中立、本地优先（无云账号 / 云登录 / OAuth / 云同步 / 云托管 / 云市场抓取，无 DeepSeek 专属适配）。

## 合并分支

| 分支 | 提交 | 主题 |
|---|---|---|
| `v404-cli-max-tokens` | `71a492d` | 修复 CLI 中 `max_tokens` 未映射进运行期，并统一 Config → AgentConfig 的全部运行期字段映射（18 文件 +1464/-360） |

## 修复 `max_tokens` 未映射进运行期（`v404-cli-max-tokens`）

- **根因**：`AgentConfig` 结构体根本没有 `max_tokens` 字段，请求构造处把 `max_tokens` 写死为 `None`，导致 `[model].max_tokens`（默认 16384）在任何前端都没有到达 provider；GLM / Qwen 等带 budget 的方言在 `max_tokens = None` 时还会回落到实际 4096 的输出上限，表现为"回复被截在 4096 个 token"。
- **修复**：
  - `AgentConfig` 新增 `max_tokens: Option<u32>`，请求构造改为传入 `self.config.max_tokens`；
  - `ModelConfig::request_max_tokens()` 把 `0` 视为"未设置"（返回 `None`，沿用 provider 默认），正数原样下发；`close ask --max-tokens`、SDK `initialize` 的 `maxTokens` 也接入同一字段（0 与非正整数显式拒绝）；
  - 预算方言下已配置的上限不再被 4096 回落值截断；CLI 的 repair 请求同样遵守 `[model].max_tokens`。
- **统一映射器 `AgentConfig::apply_config(&Config)`**：GUI、TUI、`close ask` / headless、automation、workflow worker、子 Agent（`spawn_agent`）全部改走同一个映射器，同一份 `config.toml` 在任何入口产生同一套运行参数；各入口只在调用后叠加自己的临时覆盖（provider id、cwd、会话、工具策略、CLI flag）。

## 同批同类映射缺口修复（`v404-cli-max-tokens`）

- **OpenAI wire 序列化 `temperature`**：`temperature` 早已存在于 `AgentConfig` / `ChatRequest`，但 OpenAI 兼容 wire 从未序列化它（Anthropic / Gemini 已支持）；现在非推理专用模型会带上 `temperature`，o 系列 / gpt-5+ 等推理专用端点则保持不发送。
- **各入口漏传字段补齐**：`[tools]` 的 `judge_timeout_ms`、`approval_timeout_secs`、`context_warn_pct` / `context_compact_pct` / `context_reset_pct`、`retry_policy`、`[compaction]` 引擎、`max_turn_secs`、`max_parallel_tool_calls`、`intercept`、`judge_enabled`；`[model]` 的 `max_steps`、`autonomy_level`、`trust_mode`、`paranoid_mode`、`confirm_timeout_secs`、多模态能力（vision/video/audio）与 reasoning/effort。
- **工具并发与超时门限**：新增 `ToolConfig::apply_process_runtime()`，CLI / headless / ask / automation 与 GUI 一样把 `tool_concurrency`、`tool_queue_limit`、`tool_queue_wait_secs`、`default_tool_timeout_secs`、`max_tool_timeout_secs` 推入全局执行门；`[tools].timeout_secs` 在 CLI 各路径一致生效。
- **wire / 窗口 / reasoning 统一解析**：新增 `Config::effective_wire_api()`、`Config::effective_reasoning()`、`Config::thinking_wire_for_legacy()`，活动 `[[profiles]]` 优先于陈旧的 `[model]` 段，避免 Anthropic provider 被误判为 OpenAI 而选错提示词契约。
- **ACP / SDK / serve / parity**：ACP 与 SDK 在未显式指定 effort 时跟随用户配置、显式 `off` 仍覆盖；`close settings show/set` 暴露 `max-tokens`（1024–131072，与 GUI 通用页同字段）；serve 队列回合补齐新字段。

## 回归测试

- `close-cli/tests/v404_cli_config_mapping.rs`（7 个）：`close ask` 的 `max_tokens` / `temperature` / 活动 profile 映射、`--max-tokens` 覆盖、`max_tokens = 0` 视为 provider 默认、automation goal drive 映射、CLI 各构造点共享 `apply_config`、`settings show/set max-tokens`。
- `close-core/tests/v404_config_mapping.rs`（3 个）：每个 Config 拥有的运行期字段都到达 `AgentConfig`、只有文档约定的字段把 0 当默认、`effective_wire` 跟随 profile。
- `close-gui/tests/v404_gui_config_mapping.rs`（1 个）：GUI 的 foreground / background jobs / workflow automation 三处构造点均走 `apply_config`。
- `close-core/src/openai_provider.rs` 新增单测：`temperature_reaches_the_wire_except_on_reasoning_only_openai_models`、`configured_output_cap_is_not_clamped_to_the_4096_fallback_for_budget_dialects`。
- `close-cli/src/tui/mod.rs` 新增单测：`the_terminal_maps_max_tokens_and_every_configured_runtime_field`。

## 版本元数据与文档

- 全域版本迁移到 4.0.4：根 `Cargo.toml`、各 crate `Cargo.toml`、`Cargo.lock`、`close-core/src/lib.rs` 的 `CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、`sdk/python/pyproject.toml`、`sdk/ts/package.json`、`COMMIT.txt`。
- 同步更新 `AGENT_ATLAS.md`、`AI_HANDOFF.md`、`docs/ARCHITECTURE.md`、`docs/README.md`、`docs/v3/INSTALL.md`、`README.md` 与 `gen_handoff.py` 模板，并用 `python3 gen_handoff.py --write` 重新生成 67 份 HANDOFF。
- 提示词快照哈希因提示词头部版本串（`CORE_VERSION` 4.0.3 → 4.0.4）变化而重新记录于 `close-core/tests/v110_prompt_pack.rs`；未放宽或删除断言。
- 新增本文件 `docs/CHANGELOG-4.0.4.md`；未改动历史 `docs/CHANGELOG-4.0.0.md`、`4.0.1`、`4.0.2`、`4.0.3` 与 `docs/evidence/`。

## 已知限制

- 4.0.0 / 4.0.1 / 4.0.2 / 4.0.3 的已知限制保持不变（见 [CHANGELOG-4.0.3.md](./CHANGELOG-4.0.3.md#已知限制)、[CHANGELOG-4.0.2.md](./CHANGELOG-4.0.2.md#已知限制)、[CHANGELOG-4.0.1.md](./CHANGELOG-4.0.1.md#已知限制) 与 [CHANGELOG-4.0.0.md](./CHANGELOG-4.0.0.md#已知限制)）。
- Close 模式本版继续保持 Beta。
- `[model].max_tokens = 0` 表示沿用 provider 默认（不发送 `max_tokens`）；推理专用 OpenAI 端点（o 系列 / gpt-5+）仍会忽略 `temperature`。
- 历史 `docs/evidence/` 下的日志与旧 `CHANGELOG-*.md` 是历史记录，保留旧版本字样，不随本次升版改写。
