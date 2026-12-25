# CHANGELOG — 4.0.3

> 发布日期：2026-12-20。版本号在全树统一为 **4.0.3**（根 `Cargo.toml`、`CORE_VERSION`、`tauri.conf.json`、`runtime-manifest`、`runtime-lock/*.json`、`Cargo.lock` 的 close-* 包、SDK 清单与各 `HANDOFF.md`）。历史 `CHANGELOG-*.md` 保持原样，不重写。

4.0.3 是在 4.0.2（main @ `3a446bf`）之上的小版本，合并 `v403-cli-stop`（`4caef30`）。源码树继续保持中立、本地优先（无云账号 / 云登录 / OAuth / 云同步 / 云托管 / 云市场抓取，无 DeepSeek 专属适配）。

## 合并分支

| 分支 | 提交 | 主题 |
|---|---|---|
| `v403-cli-stop` | `4caef30` | CLI 遵守 `[tools] max_turn_secs`，失败回合显式报错（修复"CLI 跑长任务 30 分钟整自己停了"） |

## CLI 遵守 `[tools] max_turn_secs`（`v403-cli-stop`）

- **根因**：用户用 `close` CLI 跑长任务，配置了 `[tools] max_turn_secs = 0`（不限时），但 CLI 侧四处构造 `AgentConfig` 时都漏传该字段，回落到 `AgentConfig::default()` 的 1800 秒；会话因此在 30 分钟整被墙钟取消，而 TUI 又把失败回合一律记成 `completed`，表现为"莫名其妙就停了"。
- **修复四处构造点**：`close-cli/src/tui/mod.rs`（`build_agent_config`）、`close-cli/src/main.rs`（`run_agent_in`）、`close-cli/src/automation_cli.rs`（`run_session_turn`）、`close-cli/src/headless.rs`（`run_turn_with_cwd_lock`）全部传入 `cfg.tools.max_turn_secs`，与 GUI 同口径：`0` 表示无截止时间，自定义值按配置生效。
- **失败回合不再伪装成完成**：TUI 检查 `out.terminal`，为 `Terminal::Failed { stage, cause }` 时把会话记录状态写为 `failed`（而非 `completed`），并发送 `AgentEvent::Error("Turn failed (<stage>): <cause>")` 显示失败原因，不再把半截回答渲染成正常 Done。
- **回归测试**：`close-cli/src/tui/mod.rs` 的 `agent_config_tests::the_terminal_honours_the_configured_turn_wall_clock` 断言 `max_turn_secs = 0` 与 `90` 都原样传到终端 agent（新树通过，旧树失败：`build_agent_config` 传回默认 1800）。
- **范围说明**：本版只修 `[tools] max_turn_secs` 与失败回合状态展示；审批超时 `0` 的语义不在本版改动范围，保持原样。

## 版本元数据与文档

- 全域版本迁移到 4.0.3：根 `Cargo.toml`、各 crate `Cargo.toml`、`Cargo.lock`、`close-core/src/lib.rs` 的 `CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、`sdk/python/pyproject.toml`、`sdk/ts/package.json`、`COMMIT.txt`。
- 同步更新 `AGENT_ATLAS.md`、`AI_HANDOFF.md`、`docs/ARCHITECTURE.md`、`docs/README.md`、`docs/v3/INSTALL.md`、`README.md` 与 `gen_handoff.py` 模板，并用 `python3 gen_handoff.py --write` 重新生成 67 份 HANDOFF。
- 提示词快照哈希因提示词头部版本串（`CORE_VERSION` 4.0.2 → 4.0.3）变化而重新记录于 `close-core/tests/v110_prompt_pack.rs`；未放宽或删除断言。
- 新增本文件 `docs/CHANGELOG-4.0.3.md`；未改动历史 `docs/CHANGELOG-4.0.0.md`、`CHANGELOG-4.0.1.md`、`CHANGELOG-4.0.2.md` 与 `docs/evidence/`。

## 已知限制

- 4.0.0 / 4.0.1 / 4.0.2 的已知限制保持不变（见 [CHANGELOG-4.0.2.md](./CHANGELOG-4.0.2.md#已知限制)、[CHANGELOG-4.0.1.md](./CHANGELOG-4.0.1.md#已知限制) 与 [CHANGELOG-4.0.0.md](./CHANGELOG-4.0.0.md#已知限制)）。
- Close 模式本版继续保持 Beta。
- `[tools] max_turn_secs` 只控制单回合墙钟；审批超时语义独立，本版未改动。
- 历史 `docs/evidence/` 下的日志与旧 `CHANGELOG-*.md` 是历史记录，保留旧版本字样，不随本次升版改写。
