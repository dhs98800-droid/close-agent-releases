# Close Agent 4.4.0

4.4.0 聚焦三件事：模型可见提示词大幅松绑、发布与自动更新配置统一、主流厂商最新思考强度方言适配；同时完成全域升版、个人路径清理与交付链路复核。不引入云端能力、账号登录或平台限定依赖，源码树保持平台中立。

## 1. 模型可见提示词松绑（≥40%）

### 实测对比（隔离空工作区，`build_system_prompt_for_wire`，61 个内置工具，无第三方 skill）

| wire | 4.3.1（字符） | 4.4.0（字符） | 削减 | 估算 token（字符/3.5，4.3.1 → 4.4.0） |
|---|---:|---:|---:|---|
| openai | 18,909 | 11,237 | **-40.57%** | ~5,402 → ~3,210 |
| anthropic | 18,931 | 11,309 | **-40.26%** | ~5,408 → ~3,231 |
| local | 18,716 | 11,205 | **-40.13%** | ~5,347 → ~3,201 |

协议/系统提示词资产合计（三份 wire 合同 + DEFAULT/各纪律块/压缩/计划/步数/切换/手册模板）：
**29,385 → 12,986 字符（-55.8%）**；三份 wire 合同本身：**10,836 → 5,167 字符（-52.3%）**
（openai 3,669→1,709；anthropic 3,691→1,781；local 3,476→1,677）。

### 改了什么

- `close-core/prompts/{openai,anthropic,local}.md`：保留七节结构与各节实质内容（每节正文仍 ≥40 字符、合同总长 ≥1,500 字符），删去重复的口水条目；把 "you must / you should / MUST" 式命令改为陈述式约定，给模型更多判断空间。
- 系统提示词构建块（`close-core/src/agent/mod.rs`、`agent/prompt.rs`、`prompts.rs`）：DEFAULT_SYSTEM_PROMPT、DONE 终止合同、WORKSPACE PANEL、CHARTS、CONTEXT、THINK BEFORE YOU ACT、ACT-FIRST、HARD CONSTRAINTS、TODO CHECKLIST、TOKEN ECONOMY、TOOL CHOICE、TOOL FLOW、QUALITY GATES、压缩摘要模板/合并指令、MAX_STEPS、PLAN 模式工作流、PLAN→BUILD 切换、CRAFT LOOP、ADVISOR 关系说明、PROJECT CONVENTIONS 包装均压缩。
- `close-core/manual.md`：2,510 → 707 字符，保留 `tool_help` schema 契约、`{{TOOL_TABLE}}` 动态工具索引、终止标记规则（LAST non-empty line / ALONE）、安全底线（journal/trash/数据目录不可碰、高风险 ask_user）与截图说明。
- `skills/office/SKILL.md` 与 `close-core/src/skill_pack.rs` 的技能目录头/office 条目文案收紧（技能本身与其 triggers 保留，`use_skill(name)` 与 BEFORE planning or acting 提示保留）。
- Close 模式编排提示（`close-gui/src/close_ops.rs`）与压缩检查点提示（`close-core/src/compaction_engine/mod.rs`）同步压缩；paranoid 模式文案去除 MUST。
- **底线保留**：安全/审批不变量、HIGH-RISK 九类表、不可信工具输出声明、终止合同语法、`tool_help`+`tool_choice` 工具契约、全部 61/79 个工具名与一行用途索引、技能目录、内嵌手册均保留；模型可见面（合同、手册、索引、摘要/计划/步数提示、技能包等）保持**全英文**，`model_surface_english` 7/7 通过。
- 按既有规则重录 `close-core/tests/v110_prompt_pack.rs` 三份快照哈希（新值：openai `0xa6b36bae0f0dc861` / anthropic `0xc592479e6c7bd56e` / local `0x9b4e424b241d8e14`；注释中写明四处具名变更与前值）；未删测试、未加 `#[ignore]`、未放宽任何断言。

## 2. 发布配置与自动更新一致性

- 权威仓库统一为 **`dhs98800-droid/close-agent-releases`**（owner `dhs98800-droid`，name `close-agent-releases`，manifest URL `https://github.com/dhs98800-droid/close-agent-releases/releases/latest/download/latest.json`）：
  - `docs/release-format.toml` [repo] owner/name/manifest_url；
  - `.github/workflows/release.yml` 的 `--repo`（原 `close-agent/close-agent` 已改）；
  - `close-core/src/update/mod.rs` 新增 `DEFAULT_UPDATE_REPO` / `DEFAULT_MANIFEST_URL` 常量；
  - CLI 未配置更新源时的提示改为 `close settings set update-source dhs98800-droid/close-agent-releases`；设置页占位地址与示例配置 `config.example.toml` 同步；README / USER_MANUAL / RELEASE-FORMAT / v3/UPDATE-SETUP 示例全部指向同一仓库。
  - 新增 `scripts/check-release-config.py`（校验上述四处一致、produced_by 真实存在、changelog gate 路径），并在 release.yml 与 `scripts/tests/test_release_config.py`、`close-core/tests/v440_release_config.rs` 中设防。
- **CHANGELOG gate**：release.yml 原检查仓库根 `CHANGELOG-$V.md`，而 4.x 记录位于 `docs/` 且随源码包发布。现改为优先检查 `docs/CHANGELOG-$V.md`（兼容旧版根目录文件），v4.4.0 tag 下命中 `docs/CHANGELOG-4.4.0.md`；与交付目录中的 CHANGELOG 及源码包内文件保持一致。
- **update_assets 真实状态**：
  - macOS：新增 `scripts/package-macos-app-zip.sh`，由 `scripts/build-macos-dmg.sh` 在 DMG 校验后调用，把已 ad-hoc 签名的 `Close Agent.app` 打成 `Close-Agent-<ver>-macos-<arch>.zip`（根目录为 `Close Agent.app/`，kind `app-bundle-zip`）；`build.sh --with-dmg` 一并产出；`build-macos.yml` 上传该 zip。交付仍为 DMG（不产 DMG ZIP），app-bundle ZIP 是给 updater 的更新单元。
  - Windows：`build.ps1` 只产出 NSIS `.exe` 手动安装包，没有 portable 目录 zip，`produced_by` 明确标为 `none yet (...)`；不虚构自动更新单元。
  - Linux：`build-linux-packages.sh` 可校验 AppImage，但 linux 目标在 `build/targets.toml` 中 `verified = false`，`produced_by` 注明无已发布资产。
  - `scripts/release-manifest.py` 继续跳过 `.dmg` / `.exe` / `.deb`（manual download only），release.yml 干跑只放真实产出的 macOS zip 与手动 dmg/exe，断言 `platforms == {"macos-aarch64"}` 且 dmg/exe 被跳过。
  - README/手册/更新文档中的 "Signed auto-update flow" 改为如实表述：**清单由 Ed25519 签名 + sha256/size 校验，安装包本身仍是 ad-hoc/自签名**；并写明 macOS/Windows/Linux 的资产现状。

## 3. 个人路径 / 邮箱 / 个人痕迹审计

- 全仓 tracked 文件检索个人用户名、个人邮箱与家目录绝对路径：
  - 源码、配置、构建脚本、workflow、README 与 docs（除 `docs/evidence/`）中**没有任何个人路径或私人邮箱**；配置与文档署名为团队名 **Cognition Assembly** 或通用占位。
  - `docs/evidence/` 历史日志中有 58 个文件出现本机家目录绝对路径（共 365 处、无邮箱）；已统一中性化为通用占位用户名 `user`（该目录本就由 `package-source.sh` 排除、`verify-source-package.py` 也禁止进入源码包）。
- 测试夹具里的家目录路径使用 verify 允许名单内的通用占位符（me / x / user / example 等）。
- **Git 历史**未改写（旧提交作者信息含本机机器名与个人用户名）；如确需公开重写历史，建议单独执行 `git filter-repo --replace-refs delete-no-add --mailmap <team mailmap>` 并重新打 tag/通知协作者，本轮只记录方案，不执行。

## 4. 主流厂商思考强度方言适配

- **OpenAI**：新增 `OpenAIXHigh` 方言（`openai-xhigh`）：`*-codex-max` 模型自动识别，`reasoning_effort` 支持 `low|medium|high|xhigh`（Max→`xhigh`），无 OFF 形态；普通 gpt-5.1/5.2 保持既有 `none|low|medium|high` flexible 方言；provider 对 xhigh 走 `max_completion_tokens` 并省略 temperature；probe 允许测量到 `xhigh`。
- **Anthropic**：原生 `/v1/messages` provider 按 effort 选择 thinking `budget_tokens`（Low 1024 / Medium 4096 / High 16384 / Max 31984，仍受 `max_tokens - 1024` 约束）；Claude 4.5+/5.x（opus/sonnet/haiku 4.5+、claude-4.5、claude-5+）额外发送 `output_config: {"effort": "low|medium|high"}`（Max 夹到 high），旧模型只发 budget，不伪造字段。
- **Gemini**：原生 provider 生成 `generationConfig.thinkingConfig`：Gemini 3 使用 `thinkingLevel`（low/high），Gemini 2.5 使用 `thinkingBudget`（1024/8192/24576）；thinking 关闭时不发字段；OpenAI 兼容层沿用 `thinking_config` / `thinking_level`。
- **Qwen**：`qwen3.5+` 与 `qwen4+` 自动切到 hybrid 方言（OFF 同时发 `enable_thinking:false` + `thinking_budget:0`，档位 1k/4k/8k/16k），`qwen3-max` 等仍用旧 DashScope 方言。
- **DeepSeek / GLM / Kimi（复核保持最新口径）**：DeepSeek `thinking.type` + `reasoning_effort: high|max`；GLM 5+ `reasoning_effort: low|high|max`（无 medium、不可关闭）；Kimi K3+ `thinking.type` + `reasoning_effort: low|medium|high`（K2 保持开关）；版本号向上开放（glm-6/kimi-k4/k5 等自动归类）。
- **测试**：新增 `v440_codex_max_gets_xhigh_tier_and_plain_gpt5_keeps_its_dialect`、`v440_qwen35_hybrids_use_the_budget_zero_off_form`、`providers::anthropic::tests::effort_reaches_budget_and_supported_output_config`、`providers::gemini::tests::reasoning_effort_maps_to_native_thinking_config`；既有 vendor/relay/拒绝检测测试全部通过。

## 5. 全域升版与交付

- 版本 4.4.0 同步：根与全部成员 `Cargo.toml`、`Cargo.lock`、`close-core/src/lib.rs` CORE_VERSION、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、7 份 `build/runtime-lock/*.json`、`COMMIT.txt`、`AGENT_ATLAS.md`、`docs/ARCHITECTURE.md`、`sdk/python/pyproject.toml`、`sdk/ts/package.json`、README / 文档索引与本 CHANGELOG。
- 提交作者：`Cognition Assembly`（按任务约定 `git -c user.name/user.email`，仅影响新提交，不改历史）。
- 交付：`Close Agent_4.4.0_aarch64.dmg`（仅 DMG，不产 DMG ZIP）、中立源码包 ZIP（verify PASS，无竞品名、无个人路径、平台中立、单文件 ≤10,000 行）、安装说明、CHANGELOG、REVIEW-PROMPT、logs/、SHA256SUMS、FILE-SIZES；安装到 `/Applications/Close Agent.app` 并核对版本/codesign/build-info 与 `~/.close-code/config.toml` 哈希不变。

## 6. 验证记录

（见交付目录 `logs/`：全量 `cargo test --workspace --no-fail-fast -- --test-threads=1`、静态门禁、源码包 verify、DMG 校验与安装核对日志。）
