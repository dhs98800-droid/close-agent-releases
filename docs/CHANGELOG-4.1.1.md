# Close Agent 4.1.1

4.1.1 是一次修复与清理版本：修复 4.1.0 拆分 `close-cli/src/main.rs` 时留下的条件编译导入遗漏（非 Unix / Windows 目标编译报 E0432），并按 2026-12-22 的要求把交付源码树中残留的第三方竞品产品/项目名称全部中性化，随后把全仓库版本统一到 4.1.1。

## 1. CLI 编译修复（E0432）

- **根因**：4.1.0 把 `main.rs` 拆成 `cli/run.rs`、`cli/commands_ops.rs`、`cli/commands_session.rs` 时，把仅在 Unix 上编译的 `note_sigint` 移到 `cli/run.rs` 并标了 `#[cfg(unix)]`，但 `main.rs` 仍保留了无条件的 `use run::note_sigint;`。macOS / Linux（`unix` 为真）不受影响，Windows（`not(unix)`）在 bin 目标上报 `error[E0432]: unresolved import run::note_sigint`。
- **修复**：删除这条未使用的导入（`note_sigint` 只在 `run.rs` 的 `install_interrupt_cancel` 内使用，`main.rs` 不需要它）。
- **同类核查**：逐条检查 `close-cli` 与 `close-core` 拆分后的模块引用与 `#[cfg]` 分支（含 `unix` / `not(unix)` / `windows` / `macos` / `not(macos)`）；在 macOS 主机上模拟 `not(unix)` 配置重跑 `cargo check -p close-cli --all-targets`，修复前唯一错误就是上述 E0432，修复后 0 error；再对仓库与 clean 源码包（独立 `CARGO_TARGET_DIR`）分别跑 `cargo check -p close-cli --all-targets` 与全 workspace 全目标编译，全部通过。

## 2. 源码树名称中性化

按本次要求（优先于旧的“不改历史 CHANGELOG”约定），对会进入源码包与随附交付文档的内容做全仓扫描与中性化：

- **第三方产品/项目名称**：源码、注释、测试、提示词、docs、历史 CHANGELOG、REVIEW-PROMPT、HANDOFF、AGENT_ATLAS、脚本与门禁里的竞品产品/项目名全部清除，改为中性协议/能力表述。
- **文件改名/删除**：原以竞品命名的能力对照文档已改名为 `docs/CAPABILITY-MATRIX.md` 并改写为本地能力覆盖矩阵；开发树中历史竞品命名差距清单已删除；TUI 历史样例文件已改名；相关文档引用、`scripts/package-source.sh` 排除项、`scripts/doc-claims.py` 与测试同步更新。
- **外部协议适配标识符中性化**（功能与断言强度不变，测试仅同步改名）：
  - 外部子 agent provider 统一为协议名：`stream-json`（原第三方 stream-json CLI 适配，环境变量 `CLOSE_STREAM_JSON_BIN`）、`app-server`（`CLOSE_APP_SERVER_BIN`）、`acp`（`CLOSE_ACP_BIN`）、`agent-sdk`（`CLOSE_AGENT_SDK_BIN`）；mock 二进制、工具 schema、CLI 帮助与测试同步更新。
  - hooks 兼容方言改为中性的 `settings-json` 与 `hooks-json`，配置目录改为 `.agent-config` / `.agent-hooks`，环境变量占位符改为 `HOOK_PLUGIN_ROOT` / `HOOK_PROJECT_DIR`；`close hooks list` 输出与测试同步更新。
  - `scripts/brand-allowlist.txt` 移除已不再使用的第三方 CLI 集成标识，只保留通用模型/厂商标识。
- **保留了什么、为什么**：通用模型 provider 配置里的厂商/模型标识（如 `deepseek-*` 模型名、`api.deepseek.com`、`claude-*` 模型名、`anthropic`/`openai`/`gemini` wire 家族与厂商预设）保留——它们是用户可配置的通用 provider 能力值，不是竞品产品名；`benchmarks/` 的本地测试驱动 `support/harness.py` 与通用英文 “test harness” 保留（不是产品名）；历史 CHANGELOG 中与模型厂商端点/模型名相关的功能性记录保留。
- **门禁**：`brand-check.py`（0 违规）、`platform-audit.py`、`doc-claims.py`、`map-check.py`、`local-only-audit.py`、`i18n-docs-check.py`（哈希已按 `--write` 重录）、`workflow-audit.py`、`generate-runtime-lock.py --verify`、`check-pin.py` 与 `scripts/tests` 全部 0 不符。

## 3. 版本与元数据

- 全域版本 4.1.1：根与全部成员 `Cargo.toml`、`Cargo.lock`、`CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、SDK 清单（`sdk/python/pyproject.toml`、`sdk/ts/package.json`）、`COMMIT.txt`。
- 活文档同步：`AGENT_ATLAS.md`、`AI_HANDOFF.md`、`docs/ARCHITECTURE.md`、`docs/README.md`、`docs/HANDOFF.md`、`README.md`、`docs/v3/INSTALL.md`、`gen_handoff.py`，并重建全部 `HANDOFF.md`。
- `v110_prompt_pack` 快照按既有规则重录（版本号 4.1.0 → 4.1.1 改变提示词头部版本串），未放宽任何断言或预算。
- 历史 `docs/CHANGELOG-4.0.*.md`、`docs/CHANGELOG-4.1.0.md` 仅按本次要求做名称中性化处理，其余内容不改写。

## 4. 本地能力对照补齐（仅本地，不上云）

按 2026-12-22 12:37 的澄清，恢复对本地离线能力的对照；云端/账号/OAuth/同步/托管类功能一律不做、不引入：

- **Workflow 脚本节点（`script`）**：工作流 DAG 新增 `script` 步骤类型，在进程内有界 JS 引擎（boa，无文件/网络/进程绑定）中运行，读取 JSON 数据全局 `args` 与 `steps`（前序步骤输出），完成值（completion value）作为步骤输出，可被后续步骤模板引用；带循环/递归/栈上限与与其它步骤一致的失败分类（`WORKFLOW_FAILED`）。同步更新 `workflow` 工具说明与 `docs/CAPABILITY-MATRIX.md` 的第 24 项；新增单元测试覆盖正常求值、异常失败与空脚本校验。
- **未在本版完成的本地对照缺口（如实记录，见 `docs/CAPABILITY-MATRIX.md`）**：微内核「一切皆插件」的进一步服务化、工具族细分缺口（计划退出工具、IM 模型可见工具、插件管理/市场工具、worktree 工具、子 agent 控制工具）、OpenAI Responses wire、ACP 每会话 MCP 挂载与图像/音频 prompt、serve 的 Unix socket / 审批等待持久化、7 门叠加语言完整翻译与 Office 外部版式渲染联调。本次不引入任何云账号、云同步、云托管或云厂商专属适配。

## 5. 验证

- 全量 `cargo test --workspace --no-fail-fast`：隔离 `CLOSE_CODE_HOME` / `CLOSE_CODE_DATA_DIR`、`CLOSE_CODE_KEYRING=memory`、`--test-threads=1`，0 failed。
- 源码包：clean `git archive` 打包，`scripts/package-source.sh` 生成的 `Close-Agent-Source-4.1.1.zip` 通过 `scripts/verify-source-package.py`（PASS），独立 `CARGO_TARGET_DIR` 解压后 `cargo check -p close-cli --all-targets` 通过。
- 自研源码单文件 ≤ 10,000 行；静态门禁全部 0 不符。

## 6. 已知限制

与 4.1.0 相同（见 `docs/CHANGELOG-4.1.0.md` 与 `docs/CAPABILITY-MATRIX.md`）。本次未新增云端能力、账号登录、云同步或竞品专属适配；源码树保持平台中立。`docs/evidence/` 不进入源码包（其中仍被仓库跟踪的历史文本也按本次要求去除了竞品名）。
