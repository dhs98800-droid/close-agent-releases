# Session open benchmark

## Measured path

Opening one stored conversation through the real CLI reader (close session show --json).

## Workload

Seeds one session with 12 synthetic messages (rows + FTS entries matching the product schema) and opens it repeatedly.

## Capability check

The command exits 0 and returns JSON with all 12 messages.

## Budget

Median wall-clock ceiling: 2000 ms in the ci profile; at least 5 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/session-open.
