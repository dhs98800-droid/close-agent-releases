# Agent loop and turn outcomes

`close-core/src/agent/` is the ReAct loop: build the prompt, request the
model, execute tool calls, decide whether the turn is finished. Everything else
in the kernel exists to make one iteration safe and observable.

## One iteration

1. `prompt_pack.rs` and `manual.rs` assemble the system prompt; the rendered
   tool manual is injected directly (invariant I4).
2. `context_manager.rs` and `context_budget.rs` account for the prompt budget
   and trigger compaction through `compact_policy.rs` when pressure rises.
3. A provider call runs through `providers/` (see `docs/subsystems/providers.md`).
4. Streamed tool calls pass through the loop guards, the plan ledger and the
   strategy ledger before execution.
5. `turn_outcome.rs` records the terminal state with supporting evidence.

## Guards against dead ends

- `loop_guard.rs` treats a repeated identical call with the same observation as
  a step that produced no new information.
- `plan_ledger.rs` does not accept a model's claim that a step is complete; a
  completion must come with evidence.
- `strategy.rs` deterministically changes approach after consecutive failures.
- `verdict.rs` defines the terminal marker grammar (`[DONE]`/`[FAILED]`/
  `[BLOCKED]`) shared with the prompt, checked by `prompt_parity.rs`.
- `goal` and turn caps bound runaway loops; cancellation is checked at every
  await point in the step loop.

## Sub-agents and sessions

`subagent_pool.rs` caps concurrent sub-agents with a bounded queue;
`worktree.rs` isolates a sub-agent in its own git worktree when requested;
`session_kernel.rs` gives each conversation an independent cancellation token;
`task_ledger.rs` records what is running across conversations.

## Tests

`prompt_budget.rs`, `prompt_parity.rs`, `r11_compaction.rs`,
`v110_loop_wiring.rs`, `v110_turn_outcome.rs`, `v113_stop_abort.rs` and the
`v306_*` contract suites pin loop behaviour, compaction, cancellation and the
ledgers.
