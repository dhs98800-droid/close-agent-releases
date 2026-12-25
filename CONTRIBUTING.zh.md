# 为 Close Agent 做贡献

Close Agent 是本地优先的桌面 AI 编程代理，使用 Rust 编写：内核（`close-core`）、
带内嵌纯 JS Web UI 的本地 axum 服务（`close-gui`）、终端界面与 CLI
（`close-cli`）、App Server 线协议（`close-app-server`），以及围绕它们的
沙箱与插件 crate。本文是从干净检出到可评审改动的短路径；机器校验的规则与不变量在
`docs/ARCHITECTURE.md`。

## 开始之前

- 阅读 `docs/ARCHITECTURE.md`（不变量 I1–I9）、`AGENT_ATLAS.md`（每个文件归谁管）与 `docs/README.md`（文档索引）。
  如果不变量与任务冲突，停下并报告 —— 不要削弱不变量。
- 使用干净分支或 linked worktree。不要在 `~/.close-code` 内提交，也不要触碰
  真实钥匙串条目：所有测试都写入 `CLOSE_CODE_DATA_DIR` 与 `CLOSE_CODE_HOME`，
  请把两者都指向临时目录。
- 源码树必须保持中立：平台专用 API 必须放在 `#[cfg(...)]` 或运行时探测后面，
  不能靠默认开启的平台特性。

## 构建与测试

```bash
# Static gates (no compiler, a few seconds)
python3 scripts/platform-audit.py .
python3 scripts/doc-claims.py .
python3 scripts/map-check.py .
python3 scripts/workflow-audit.py .
python3 scripts/i18n-docs-check.py .
python3 scripts/check-pin.py --self-test

# CLI/TUI and GUI unit + integration tests (isolated data dirs)
CLOSE_CODE_DATA_DIR=/tmp/close-iso/data CLOSE_CODE_HOME=/tmp/close-iso/home \
  cargo test -p close-cli --test v320_cli_i18n -- --test-threads=1
CLOSE_CODE_DATA_DIR=/tmp/close-iso/data CLOSE_CODE_HOME=/tmp/close-iso/home \
  cargo test -p close-gui --test v320_i18n_locales -- --test-threads=1
```

统一构建入口是 `build.sh`（macOS/Linux）与 `build.ps1`（Windows）。CI 调用
同一个入口；不要另加私有构建管线。

## 修改代码

- **工具**：新增 `close-core/src/tools/<name>.rs`，在 `BUILTIN_TOOL_NAMES` 中注册，
  并在 `MODEL_EXPOSED_TOOLS` 中决定是否暴露；永远不要手改文档里生成的工具清单。
  工具手册会直接注入系统提示词（不变量 I4）。
- **界面文案**：所有用户可见字符串放在 `close-gui/web/i18n-core.js`（en + zh 完整）
  或语言叠加文件 `close-gui/web/i18n-<code>.js`。新键必须同时加入 en 与 zh；
  核心切片键必须在每门语言中翻译。终端文案表在 `close-cli/src/i18n.rs`。
- **浏览器资产**：新增脚本或样式必须同时加入 `close-gui/web/index.html` 与
  `close-gui/src/server.rs` 的 `EMBEDDED_ASSETS`，否则页面会收到 404。
- **协议**：改动 `close-app-server` 时要遵守其 `lib.rs` 中的兼容承诺，并在同一
  提交中更新协议文档与测试。
- **写入**：每次写入都先记账再落盘，删除进入回收站（不变量 I2）。不得绕过
  `journal.rs` 或 `paths.rs`。

## 文档

受双语契约约束的文档是同一目录下的三件套：`foo.md`、`foo.zh.md` 与
`foo.i18n.yaml`。范围定义在 `docs/i18n/scope.txt`。修改任意一侧后运行：

```bash
python3 scripts/i18n-docs-check.py . --write
python3 scripts/i18n-docs-check.py .
```

`--write` 会刷新 `.i18n.yaml` 中逐节哈希；这份 diff 就是“确认两种语言说的是同一件
事”的可评审动作。两种语言的代码块与链接目标必须完全一致。

## 贡献者许可协议（ICLA）

提交包含代码、补丁、文档或其他拟纳入 Close Agent 的材料的拉取请求（下称“贡献”），
并在 PR 模板中勾选接受框，即表示你接受与 Cognition Assembly（下称“维护者”）之间的
本《个人贡献者许可协议》（ICLA）。不需要额外的签名、表单或服务。

你保留对你贡献的版权所有权。本 ICLA 不要求版权转让。

1. **版权许可。** 你授予维护者一项永久、全球、非独占、免费、不可撤销的许可，
   以复制、创作衍生作品、公开展示、公开表演、再许可和分发你的贡献及衍生作品，
   可采用项目当前许可证（MIT OR Apache-2.0），也可采用维护者未来选择的任何其他
   许可证，包括以不同条款重新许可和再发布。
2. **专利许可。** 你授予维护者及维护者分发的软件的接收者一项永久、全球、非独占、
   免费、不可撤销的专利许可，以制造、委托制造、使用、许诺销售、销售、进口及以其他
   方式转让你的贡献，范围限于你的贡献单独或与项目结合时必然侵犯的专利权利要求。
3. **你的声明。** 你声明：(a) 你有权合法授予上述许可；(b) 每项贡献均为你的原创，
   或你拥有足够权利提交该贡献并授予上述许可；(c) 若你的雇主对该贡献享有权利，
   你已获得提交许可，或雇主已放弃相关权利；(d) 你不会明知而提交侵犯第三方权利的
   材料。
4. **无担保或支持义务。** 贡献按“现状”提供，不附带任何担保；维护者没有义务使用、
   合并或支持任何贡献。
5. **对外许可。** 维护者可以当前双许可证或任何其他许可条款分发项目（包括你的贡献），
   以便项目整体能够被重新许可和再发布。

本协议不要求版权转让，你仍可为任何目的继续使用你的贡献。

在首发阶段，项目主要收集 issue 报告与 bug 反馈，主动提交的代码贡献可能不会及时评审。

## 提交与评审

- 每个工作项一个 conventional commit；显式暂存文件。
- 不得删除或 `#[ignore]` 已有测试。回归测试必须在修复前的旧树上变红，修复后变绿。
- 测得的数字必须有脚本，并在 `docs/evidence/` 保存原始输出。
- 每个前端切片不超过 4000 行；新 UI 放进新的 JS 文件。
- 不要修改历史 `CHANGELOG-*.md` 文件。

## 报告安全问题

不要在公开 issue 中包含漏洞利用细节。请遵循 `docs/security.md`（报告漏洞一节），
并附上最小复现、受影响版本、平台与配置。
