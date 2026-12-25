# Session corpus benchmark

## Measured path

Listing a synthetic multi-session corpus through close session list --json.

## Workload

Builds a cached corpus of sessions (40 in the ci profile, 12 quick, 80 full) with two messages each, then times list operations.

## Capability check

The JSON list contains at least every session id created for the corpus.

## Budget

Median wall-clock ceiling: 2500 ms in the ci profile; at least 5 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/session-corpus.
