# CHANGELOG — 4.0.2

> 发布日期：2026-12-17。版本号在全树统一为 **4.0.2**（根 `Cargo.toml`、`CORE_VERSION`、`tauri.conf.json`、`runtime-manifest`、`runtime-lock/*.json`、`Cargo.lock` 的 close-* 包与各 `HANDOFF.md`）。历史 `CHANGELOG-*.md` 保持原样，不重写。

4.0.2 是在 4.0.1（main @ `1292e89`）之上的小版本，合并三条并行分支，源码树继续保持中立、本地优先（无云账号 / 云登录 / OAuth / 云同步 / 云托管 / 云市场抓取，无 DeepSeek 专属适配）。

## 合并分支

| 分支 | 提交 | 主题 |
|---|---|---|
| `v402-multimodal` | `636fdf3` | 模型页视频 / 音频输入选项、CLI 参数、`read_media` 工具与 provider 接入 |
| `v402-close-mode` | `a8620fd` | Close 模式抖动修复（协议帧带 `session_id`、会话级重同步、rail / 侧栏不重建）与 Close 模式优化 |
| `v402-todo-zero` | `5bb4c70` | 待办清零：`close doctor` / `close completions`、CLI 三行式错误与退出码、文档清单 |

## 音视频多模态（`v402-multimodal`）

- **按模型声明视频 / 音频输入**：`ModelProfile` 新增 `video` / `audio`，`[model]` 新增 `video_enabled` / `audio_enabled`；`Config::effective_media_capabilities()` 统一解析视觉 / 视频 / 音频的生效值（`profile.<flag> || [model].<flag>_enabled`）与来源（`both` / `profile` / `user` / `off`），GUI 模型页、CLI、TUI、`close ask` 与 headless 路径共用同一口径。
- **模型页选项**：Settings → Models 新增「启用视频输入（video_enabled）」与「启用音频输入（audio_enabled）」复选框、实际生效值 + 来源提示与说明文案（i18n 中英同步）；与原有视觉开关并排。
- **CLI / 配置面**：`close models add --video --audio`；`close models list` 增加 `VISION` / `VIDEO` / `AUDIO` 列；`close settings set vision|video|audio on|off` 同时写入 `[model]` 与当前激活 profile；`config.example.toml` 增加对应字段说明。
- **`read_media` 工具**：新增第 84 个内置注册工具（`BUILTIN_TOOL_NAMES` 84 = 61 内置模型可见 + 23 隐藏；4 个 legacy alias + 19 个 retired 仍可调用；共享注册表模型可见仍为 78 = 61 + 17 主机面）。它只读取本地视频 / 音频文件，**不启动播放器、不打开任何前台窗口**；校验常规文件 / 大小（音频 64 MiB、视频 2 GiB）/ 路径策略，`ffprobe` 可用时探测元数据，视频在 `ffmpeg` 可用时按均匀间隔抽帧（默认 4 帧、上限 12 帧）；缺少 `ffmpeg` / `ffprobe` 时显式降级并在输出里说明，不崩溃、不静默空结果。该工具为能力门控工具：仅当模型声明 video / audio 输入时由 Agent 注入 wire。
- **Provider 接入**：Agent 的媒体桥在下一轮请求中附加帧 / 音频 / 视频内容：OpenAI-compatible 走 `input_audio` / 图像帧，Anthropic 走图像帧内容块，Gemini 走 `inlineData`（缺 ffmpeg 时可回退原始视频）；OpenAI 兼容方言的参数与截断保护同步更新。
- **测试**：新增 `close-core/tests/v402_multimodal_contract.rs`（声明解析、媒体分类 / 探测 / 抽帧降级、能力门控、wire 附加）、`close-gui/tests/v402_multimodal_gui.rs`（模型页 DTO / 保存 / 生效来源）、`close-cli/tests/v402_multimodal_cli.rs`（`models add --video --audio`、`settings set`、`models list` 列）。

## Close 模式抖动修复与优化（`v402-close-mode`）

- **根因**：进程级 app-server 事件流没有标记事件所属会话；每个被派发的 Close worker 帧在可见聊天里被当作「未知 turn」，大约每秒触发一次整段历史动画重载；`fold_close_task` 在每个 worker 结束时广播全局重同步，rail 允许外部 plan 重排行并自建 DOM，运行态轮询还会重建侧栏。
- **协议与会话隔离**：协议帧携带所属 `session_id`，前端过滤非当前会话的 turn；历史重同步按会话作用域收敛 / 合并 / 静默，不再随 worker 完成全局刷新。
- **rail 与侧栏原地更新**：rail 与侧栏改为原地 patch，保留滚动位置与滚动条留白，不再重排外部 plan 或重建 DOM；`close-rail.js` 视觉与交互优化；review / needs_you / brief 变化主动推送到 rail；任务停止改走条目级取消端点（按任务 + 全部停止）。
- **i18n 与 Beta 标识**：新增 / 修正文案覆盖全部九种语言（en / zh / ja / ko / de / fr / es / pt / ru）；Close 模式本版继续保持 Beta 标识；模型可见文本保持英文。
- **测试**：新增 `close-gui/tests/v402_close_jitter.rs`（帧归属过滤、重同步收敛、rail / 侧栏原地更新、滚动保持、任务取消端点）与 `close-gui/tests/v402_close_mode.rs`（Close 模式流程与文案）。

## 待办清零（`v402-todo-zero`）

- **`close doctor [--json]`**：检查 CLI / app 版本、bundle 解析、`launcher.json` 指针、`~/.local/bin/close`、PATH 与 `.zprofile` 配置块，每条给出下一步 hint。
- **`close completions <bash|zsh|fish>`**：从 clap 命令树生成补全脚本；未知 shell 走三行式错误并列出可选值。
- **三行式错误与退出码**：顶层错误统一为 `close: ✗ error: <事实>` + 缩进详情 + `hint: close --help`；退出码 1 运行失败 / 2 用法 / 3 未配置 / 4 能力策略拒绝 / 5 上游失败；`close app` 找不到 `.app` 改为三行式 + exit 1；`resolve_app_bundle` 读取 `~/.config/close/launcher.json`（与 `scripts/close-launcher.sh` 顺序一致）。
- **帮助预算**：加入新命令后 `--help` 保持 62 行预算内（不放宽断言）。
- **代码与文档清单**：`close-core/src/agent.rs` 过期的压缩 TODO 注释改为准确说明（模型摘要路径已在 GUI / TUI / checkpoint 落地）；更新 `docs/CLI-STYLE.md`、`docs/CLI-LAUNCH-PLAN.md`、`docs/UX-GAP.md`、`docs/v3/P4-cli-parity.md`、`docs/v3/BUG-BACKLOG.md`、`docs/CAPABILITY-MATRIX.md`、`README.md`、`docs/USER_MANUAL.md` —— 已补齐项标为完成，保留项写明原因。
- **测试**：新增 `close-cli/tests/v402_todo_zero_cli.rs`（doctor JSON / 文本 hint、completions 三种 shell 与未知 shell、错误格式与退出码）。

## 版本元数据与文档

- 全域版本迁移到 4.0.2：根 `Cargo.toml`、各 crate `Cargo.toml`、`Cargo.lock`、`close-core/src/lib.rs` 的 `CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、`sdk/python/pyproject.toml`、`sdk/ts/package.json`、`COMMIT.txt`。
- 同步更新 `AGENT_ATLAS.md`、`AI_HANDOFF.md`、`docs/ARCHITECTURE.md`、`docs/v3/INSTALL.md`、`docs/README.md`、`README.md`、`gen_handoff.py` 模板（工具口径 84 / 61 / 17 / 78），并用 `python3 gen_handoff.py --write` 重新生成 64 份 HANDOFF；新增本文件 `docs/CHANGELOG-4.0.2.md`。
- 未改动历史 `docs/CHANGELOG-4.0.0.md`、`docs/CHANGELOG-4.0.1.md` 与 `docs/evidence/`。

## 已知限制

- 4.0.0 / 4.0.1 的已知限制保持不变（见 [CHANGELOG-4.0.1.md](./CHANGELOG-4.0.1.md#已知限制) 与 [CHANGELOG-4.0.0.md](./CHANGELOG-4.0.0.md#已知限制)）。
- 视频抽帧与元数据探测依赖本机可选的 `ffmpeg` / `ffprobe`；缺失时 `read_media` 显式降级（Gemini wire 可在支持时回退内联原始视频，其它 wire 报告清晰英文错误）；实际多模态输入能力取决于所配模型与 provider 方言声明，本版不做云端转码或上传。
- Close 模式本版继续保持 Beta；事项自动拆解 / 自动重排 / 跨天 / 多模型编排仍留待下一版本。
- 历史 `docs/evidence/` 下的日志与旧 `CHANGELOG-*.md` 是历史记录，保留旧版本字样，不随本次升版改写。
