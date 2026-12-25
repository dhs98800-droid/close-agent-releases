# 记忆与上下文预算

上下文窗口是内核显式记账的预算，而不是无限增长的 transcript。

## 预算与压力

- `close-core/src/context_budget.rs` 持有预算与压力的纯阈值函数；
  `context_manager.rs` 把提示词分段归到 token，让 UI 显示窗口花在哪里。
- `tokenizer.rs` 用内置词表计数 token，无外部依赖。`output_truncate.rs` 是截断
  工具输出的唯一决策点。
- `compact_policy.rs` 与 `history_reduction.rs` 定义保留策略与降级阶梯；
  `prompts.rs` 持有总结模板。

## 项目与长期记忆

- `memory_store.rs` 把项目记忆存放在数据目录下；`recall` 工具通过共享工具面
  读取它。
- `repo_map.rs` 生成紧凑的“文件 → 符号 → 依赖”地图；`close map` 打印它，
  `close-core/tests/repo_map_10k.rs` 检查大仓库行为。
- `categorize.rs` 以纯函数把会话分类到文件夹/主题。

## 测试

`v110_context_budget.rs`、`v110_compact_policy.rs`、`v110_turn_outcome.rs`、
`r11_compaction.rs`、`r11_live_long_turn.rs` 与 `prompt_budget.rs` 钉住预算、
压缩与截断规则。
