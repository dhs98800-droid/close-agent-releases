# Close Agent 4.3.1

4.3.1 是 4.3.0 的两个 CLI TUI 小问题修复版：思考内容改为按每轮工具调用时间顺序显示在对应步骤处（不再全部堆在结尾），工具行/参数截断宽度随终端实际列宽自适应并响应 resize（全平台一致）。本版不改后端、GUI 与协议，不引入云端能力、账号登录或平台限定依赖；源码树保持平台中立。交付仍为 DMG（不附 DMG ZIP）＋中立源码包 ZIP＋安装说明＋CHANGELOG＋REVIEW-PROMPT。

## 1. CLI TUI 思考内容位置错乱

**现象**：4.3.0 TUI 先把多轮工具调用（tool_help/mcp_bili_status/mcp_bili_run_bili/run_shell…）全部列完，最后才出现一整段 “Thinking” 重复列表；而模型实际是一边思考一边调用工具。`close ask` 文本输出也把所有思考段收集到最后统一打印。

**根因**：TUI 的 `App` 只有一个 `reasoning: String` 累加缓冲，`AgentEvent::ReasoningDelta` 把整轮所有轮次的思考都拼进同一个字符串，`render_transcript` 在图尾（所有 timeline 条目之后）一次性渲染这个字符串；`ToolCall` 事件也不会切分思考段。`close ask` 的非 JSON 输出回调同样只把 `ReasoningDelta` 收进缓冲，结束时才在 `Answer:` 前打印一次。

**修复**：

- TUI 状态新增 `ReasoningLogEntry { text, seq }` 与 `TimelineItem::Reasoning`，`reasoning_log` 与消息、工具行共用同一单调 `seq`，`timeline()` 三路归并保持到达顺序。`ReasoningDelta` 在每个新段创建带 `seq` 的条目；`ToolCall` / 答案 `Delta` / `Done` / `Error` / `Cancelled` 关闭当前段，下一轮思考另起一段。`render_transcript` 在对应位置渲染 “Thinking” 标题 + `∴ ` dim 块，删除图尾的聚合块。
- 会话持久化与历史回放：TUI worker 增加推理缓冲，在每个工具调用边界（`with_tool_start`）与回合结束（`Done/Error/Cancelled` 之前）把该段写入会话，沿用 GUI 的形状（空内容 `assistant` 行 + `reasoning` 列，`set_message_reasoning`）。`open_session` 按存储顺序重建 `reasoning_log`、工具行（解析 `tool` 行的 meta）与消息；`resume_history` 跳过仅承载思考的空 assistant 行，不把展示段塞进模型上下文。
- `close ask` 文本输出：新增 `ask_event_lines` / `take_thinking_lines`，`ReasoningDelta` 累积待打印段，`ToolFinished`（`--trace`）先把该段以 `Thinking:` 块刷出再打印工具行，回合结束再刷出最后一段，保证多轮思考与工具行时间顺序一致；`--json` 的 `reasoning_delta` 事件顺序不变。
- 回归：`close-cli/src/tui/render.rs::v431_order_width_tests::reasoning_follows_each_tool_call_in_order`（真实 TestBackend 渲染断言 `Thinking1 < tool1 < Thinking2 < tool2 < Thinking3 < answer` 且 3 个 Thinking 标题）、`close-cli/src/tui/app.rs::v431_timeline_tests`（多轮 timeline 交错顺序 + 会话重开回放顺序）、`close-cli/src/tui/store.rs::v431_reasoning_rows`（resume_history 跳过思考承载行）、`close-cli/src/cli/commands_ops.rs::v431_ask_order_tests`（`close ask` 事件输出顺序）。

## 2. 工具行省略号宽度不自适应

**现象**：TUI 里工具行/参数行的截断宽度固定在 80 字符左右（如 `python3 -c "import sys,json; d…`），窗口开得再大，省略号位置也不变；参数负载值固定截到 100 字符。

**根因**：`tool_row::tool_row_text_lang` 先按固定字符数裁剪命令（64）、路径/模式（40）等字段，再把整行 `clip_tail(&base, 80)` 写死 80 字符；TUI 渲染层的 `fit_row` 即使按窗口宽度裁，也只能看到已经被 80 字符截短的行。`tui/render.rs::tool_payload` 的 `first_line(..., 100)` 同样是固定字符上限。事件循环也没有显式处理 `Event::Resize`。

**修复**：

- `tool_row` 新增 `tool_row_text_lang_width(lang, tool, args, ok, result, width)`：`width` 为当前终端可用显示列数（帧宽减去图标 gutter，单位是各平台一致的终端字符单元格列数，Windows 控制台同样经 crossterm/ratatui 报告列数）。内部各字段预算随 `width - 80` 的余量同步放宽，行尾裁剪改为按显示列宽（CJK/全角 2 列、emoji 2 列、组合/零宽字符 0 列、制表符按 4 列并先展开空格），失败行的 `· 失败：原因` 标记按真实列宽预留。原 `tool_row_text_lang` 保留 80 字符上限，GUI 共享文本与既有 parity 测试不变。
- TUI `render_transcript` 工具行改用宽度感知版本并继续用 `fit_row` 兜底；`tool_payload_width` 按正文可用列宽（`w - 4`）裁剪参数值。`style.rs` 的宽度计算补全 emoji / 零宽字符 / 制表符处理，并新增 `clip_ellipsis` / `expand_tabs`。
- 事件循环（普通模式与输入模式）显式处理 `Event::Resize(w, h)` 调用 `App::on_resize`，下一次绘制按新帧宽重排（ratatui 的 `Terminal::draw` 自动按后端尺寸 autoresize）；macOS / Windows / Linux 走同一套 crossterm 列宽。
- 回归：`close-cli/src/style.rs::v431_width_tests`（CJK/emoji/组合字符/零宽/制表符列宽与按列裁剪）、`close-cli/src/tool_row.rs::v431_width_tests`（60/120/200 列截断位置变化、宽字符与 emoji 不超预算、80 列与 GUI parity 行一致）、`close-cli/src/tui/render.rs::v431_order_width_tests`（不同终端宽度下工具行与参数行省略号位置变化、真实 TestBackend 从 60 列 resize 到 180 列重排、宽字符工具行不越界）。

## 3. 版本与元数据

- 全域版本 4.3.1：根与成员 `Cargo.toml`、`Cargo.lock`、`CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、SDK 清单、`COMMIT.txt`、`AGENT_ATLAS.md`、`docs/ARCHITECTURE.md`、`docs/README.md`、`README.md`。
- `v110_prompt_pack` 快照仅因提示词头部版本串 4.3.0 → 4.3.1 移动，按既有规则在隔离环境重录哈希，未放宽断言或预算。

## 4. 验证与交付

- 全量 `cargo test --workspace --no-fail-fast -- --test-threads=1`（隔离 `CLOSE_CODE_HOME` / `CLOSE_CODE_DATA_DIR` / `CLOSE_CODE_KEYRING=memory`）：**367 个测试块，5685 passed / 0 failed / 6 ignored**；前端 node 测试 37/37 通过。
- 静态门禁：platform-audit（无 cfg 守卫 0）、doc-claims（0 不符）、map-check（24/13/84/324 全 0 不符）、local-only-audit（107 surface，0 violation）、i18n-docs-check（39 对，0 problem）、workflow-audit（0 problem）、brand-check（0 不在 allowlist）、generate-runtime-lock --verify（7 locks OK）、check-pin（0 problem）、scripts/tests（91 项 OK）；自研源码单文件 ≤10000 行（over10000=0）。
- 源码包 `Close-Agent-Source-4.3.1.zip` 经 `scripts/verify-source-package.py` 校验 PASS；交付：DMG（不生成 DMG ZIP）、中立源码包 ZIP、安装说明、CHANGELOG、REVIEW-PROMPT，位于 `~/Desktop/开发/Close-Agent-4.3.1-交付/`（含 logs/、SHA256SUMS.txt、FILE-SIZES.txt）。
- 已安装 `/Applications/Close Agent.app` 4.3.1：退出实例后替换，核对 App Info.plist / 内嵌 `close --version` / build-info / codesign --verify --deep --strict 通过，`~/.close-code/config.toml` sha256 安装前后不变。
