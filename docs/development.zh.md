# 开发指南

本指南覆盖在 Close Agent 仓库中的日常开发：构建缓存、CI workflow 矩阵、特性
开关，以及回归问题的旧树红色探针流程。

## 工具链

- Rust stable（edition 2021）。工作区版本在根 `Cargo.toml` 的
  `[workspace.package]` 中；不要在功能分支里升版本。
- 脚本与门禁使用 Python 3.9+；`scripts/workflow-audit.py` 需要 PyYAML。
  浏览器客户端是纯 JS，无 Node 或 npm 构建步骤。
- 构建入口：macOS/Linux 用 `build.sh`，Windows 用 `build.ps1`。

## 复用编译缓存

完整工作区构建体积很大。把 `CARGO_TARGET_DIR` 指向已有 target 目录以复用依赖
产物，并在共享机器上限制并行度：

```bash
export CARGO_TARGET_DIR=/path/to/existing/target
export CARGO_BUILD_JOBS=2
cargo test -p close-cli --test v320_cli_i18n -- --test-threads=1
```

做基线探针时使用独立的 target 目录，避免新旧两棵树共享指纹。

## Worktree 与分支

大型对比在 `.worktrees/<name>` 下的 linked worktree 中进行：

```bash
git worktree add -b feature/name .worktrees/name main
```

`scripts/package-source.sh` 会把 `.worktrees/`、`target/` 与本地草稿排除在
中立源码包之外。

## CI Workflow

`.github/workflows/` 是一个矩阵，每个 workflow 负责一类任务：

- `ci.yml` —— 三平台测试矩阵（Linux、macOS、Windows）、Linux 编译门、静态门禁、
  真实 WebKit UI 验收。
- `e2e.yml` —— 三个操作系统上的 CLI/GUI 端到端测试。
- `sandbox.yml` —— 三平台沙箱/审批测试，以及可选的 `platform-native` PTY 特性。
- `package-smoke.yml` —— 打中立源码 ZIP、验收、解包并在解包后的树内跑门禁。
- `release.yml` —— 发布 pin 检查、打包往返与发布清单生成。
- `cross-platform.yml` —— 在声明的目标矩阵上做编译检查。
- `bench.yml` —— 能力与性能基准，保存报告。
- `i18n-docs.yml` —— 语言测试、双语文档配对与 workflow 审计。

`scripts/workflow-audit.py` 校验 YAML 合法性、action 固定版本、引用的仓库路径
以及 README 覆盖；修改任何 workflow 后都要运行它。

## 特性开关与中立性

`close-core` 的 `default = []`，只有一个可选特性 `platform-native`（Unix 上的
真 PTY）。内核沙箱后端（macOS Seatbelt、Linux bwrap→Landlock、Windows ACL）
在默认构建里按目标平台编译，并做运行时探测与 fail-closed 选择。平台专用代码
必须在 `#[cfg]` 或运行时探测之后；`scripts/platform-audit.py` 会强制检查。

## 红色探针

修复缺陷或新增门禁时，先证明测试在旧树上是红的：

```bash
git archive --format=tar <base-commit> | tar -x -C /tmp/close-baseline
cd /tmp/close-baseline
CARGO_TARGET_DIR=/tmp/close-baseline-target cargo test -p close-cli --test v320_cli_i18n -- --test-threads=1
```

把失败输出保存在 `docs/evidence/`，与通过后的运行放在一起。
