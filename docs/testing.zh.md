# 测试与门禁

Close Agent 把测试与静态门禁当作可执行的契约。本页列出如何运行、如何隔离，
以及每条门禁保护什么。

## 运行测试套件

```bash
export CLOSE_CODE_DATA_DIR=/tmp/close-iso/data
export CLOSE_CODE_HOME=/tmp/close-iso/home
mkdir -p "$CLOSE_CODE_DATA_DIR" "$CLOSE_CODE_HOME"

cargo test --workspace -- --test-threads=1
```

务必隔离数据目录：测试会写入 `config.toml`、`close.db` 与记账文件，绝不能触碰
`~/.close-code`。当套件共享进程级环境或文件系统状态时使用
`--test-threads=1`；CI 同样如此。

## 静态门禁

| 门禁 | 命令 | 保护什么 |
|---|---|---|
| 平台审计 | `python3 scripts/platform-audit.py .` | 每个平台专用 API 都在 `#[cfg]` 后 |
| 文档断言 | `python3 scripts/doc-claims.py .` | 沙箱默认值、随包载荷与版本文案与代码一致 |
| 目录地图 | `python3 scripts/map-check.py .` | `AGENT_ATLAS.md` 与 crate、工具、路径一致 |
| Workflow 审计 | `python3 scripts/workflow-audit.py .` | 工作流可解析、有文档、引用的路径都存在 |
| 仅本地审计 | `python3 scripts/local-only-audit.py .` | 用户可见面上没有账号、远程同步、厂商专属远程通道或远程扩展商店引用 |
| 双语文档 | `python3 scripts/i18n-docs-check.py .` | 范围内文档都有中英配对、结构一致、哈希匹配 |
| Pin 规则 | `python3 scripts/check-pin.py --self-test` | Pin 门禁拒绝未钉住资源、接受已钉住资源 |
| 运行时锁 | `python3 scripts/generate-runtime-lock.py --verify` | 锁文件与清单一致 |
| 源码包 | `bash scripts/package-source.sh /tmp/pkg` 后 `python3 scripts/verify-source-package.py /tmp/pkg/Close-Agent-Source-*.zip` | 中立 ZIP 布局，无泄漏的二进制或密钥 |

门禁脚本在 `scripts/tests/` 下有各自的单测；每个测试同时证明门禁会拒绝坏样本、
接受好样本。

## 前端与国际化测试

- `close-gui/tests/v300_frontend_split.rs`：五个客户端切片每片不超过 4000 行，
  按顺序加载，无需令牌即可访问。
- `close-gui/tests/v105_static_assets.rs`：`index.html` 引用的每个
  `.js`/`.css` 都是已登记的内嵌资产，返回 HTTP 200 且 Content-Type 正确。
- `close-gui/tests/v320_i18n_locales.rs`：九门语言、核心切片覆盖预算、占位符
  一致性、CJK 守卫，以及在 boa 中执行的语言归一化逻辑。
- `close-gui/tests/v313_copy_i18n.rs`：语言文件与受保护回退之外不得出现硬编码
  CJK；被引用的键必须同时存在于 en 与 zh。
- `close-cli/tests/v320_cli_i18n.rs`：真实二进制以九门语言拒绝裸 `close`，
  回执与工具行辅助函数已本地化。

## 终端界面测试

`close-gui/tests/v306_web_node_suites.rs` 用 `boa_engine` 在进程内运行随包发布
的 JS 测试套件（不需要 Node）。`close-cli/tests/tui_scenarios.rs` 把真实 TUI
帧渲染进测试后端；默认的 `App` 语言是 zh，因此既有中文快照保持逐字节一致，
而 `run_tui` 会跟随 `CLOSE_LANG` / `LC_ALL` / `LANG`。

## 回归纪律

- 不得为了让改动变绿而删除测试或添加 `#[ignore]`。
- 回归测试必须在旧树上被证明是红的（例如用 `git archive` 基线加独立的
  `CARGO_TARGET_DIR`），修复后才是绿的。
- 测得的数字需要脚本与 `docs/evidence/` 下未过滤的原始日志。
