# Agent continuation benchmark

## Measured path

Kernel boot and event-bus round trip through close self-test (the continuation/health path).

## Workload

Runs close self-test --no-color repeatedly in the isolated data directory.

## Capability check

Exit code 0, kernel task counters and the event-bus pong payload are present.

## Budget

Median wall-clock ceiling: 2500 ms in the ci profile; at least 4 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/agent-continuation.
