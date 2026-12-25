# 双语文档

Close Agent 的架构、子系统、CLI、安全与贡献文档同时以英文和简体中文维护。本页
定义配对契约与执行它的检查脚本。

## 配对契约

- 范围内每篇文档都是同一目录下的三件套：`foo.md`、`foo.zh.md` 与
  `foo.i18n.yaml`。
- 范围声明在 `docs/i18n/scope.txt`；范围之外（发布证据、历史记录）不在门禁内。
- 两种语言地位相等。配对必须整体合入：绝不允许只落一侧而不更新配对记录。
- 两种语言的代码块与链接目标必须完全一致；标题层级序列必须一致，因此一侧的
  每一节都有且只有一节对应项。

## 一致性记录

`foo.i18n.yaml` 为每个包含正文的标题节保存一条记录。键是英文标题路径
（`/architecture/layers`；根节为 `/`；重复路径追加 `~2`）。每条记录保存该节
英文与中文正文块的 16 位十六进制哈希，不含围栏代码块（它们本身就必须一致）。

```yaml
/architecture:
  en: 0123456789abcdef
  zh: fedcba9876543210
```

只修改一侧时，只有该节的哈希行变化，因此 Git 合并可以组合不同节的改动。发生
冲突意味着两个分支改了同一节：协调正文后重新生成记录。

## 检查与刷新

```bash
# check structure, pairing and hashes
python3 scripts/i18n-docs-check.py .

# refresh the consistency records after editing either side
python3 scripts/i18n-docs-check.py . --write
```

当缺少对应文件或记录、标题序列或代码块不一致、链接目标不同、或记录的哈希过期时，
检查脚本返回非 0。它还会拒绝 `docs/` 与 `benchmarks/` 下没有英文兄弟文件的
孤立 `.zh.md`。

## 已编写配对

- `CONTRIBUTING.md` —— 贡献流程与规则。
- `docs/architecture-overview.md` —— 分层、请求流、存储与前端。
- `docs/subsystems/*.md` —— 每个子系统一篇。
- `docs/cli/*.md` —— CLI 参考、TUI 按键与输出契约。
- `docs/security.md` —— 信任边界、审批、沙箱与报告方式。
- `docs/testing.md`、`docs/development.md`、`docs/glossary.md`。
