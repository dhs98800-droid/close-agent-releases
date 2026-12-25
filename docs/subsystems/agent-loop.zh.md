# Agent 循环与回合终态

`close-core/src/agent/` 是 ReAct 循环：组装提示词、请求模型、执行工具调用、
判断回合是否结束。内核中的其他一切都为了让一次迭代安全且可观测。

## 一次迭代

1. `prompt_pack.rs` 与 `manual.rs` 组装系统提示词；渲染后的工具手册直接注入
   （不变量 I4）。
2. `context_manager.rs` 与 `context_budget.rs` 统计提示词预算，压力升高时通过
   `compact_policy.rs` 触发压缩。
3. 模型调用经过 `providers/`（见 `docs/subsystems/providers.md`）。
4. 流式工具调用在执行前经过循环守卫、计划账本与策略账本。
5. `turn_outcome.rs` 记录带支撑证据的终态。

## 防止死胡同

- `loop_guard.rs` 把“同一调用拿回同一观察”视为没有带来新信息的一步。
- `plan_ledger.rs` 不采信模型自称的“已完成”；完成必须有证据。
- `strategy.rs` 在连续失败后确定性地换路。
- `verdict.rs` 定义与提示词共享的终止标记文法（`[DONE]`/`[FAILED]`/
  `[BLOCKED]`），由 `prompt_parity.rs` 校验。
- 目标与回合上限约束失控循环；取消在每个 await 点都会被检查。

## 子代理与会话

`subagent_pool.rs` 用有界队列限制并发子代理；`worktree.rs` 在需要时把子代理
隔离进独立 git worktree；`session_kernel.rs` 为每个会话提供独立的取消令牌；
`task_ledger.rs` 记录跨会话正在运行的任务。

## 测试

`prompt_budget.rs`、`prompt_parity.rs`、`r11_compaction.rs`、
`v110_loop_wiring.rs`、`v110_turn_outcome.rs`、`v113_stop_abort.rs` 以及
`v306_*` 契约套件钉住循环行为、压缩、取消与账本。
