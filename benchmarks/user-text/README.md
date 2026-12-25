# User text benchmark

## Measured path

Repository map over the real close-core sources: ingestion and compact summarization of a codebase.

## Workload

Runs close map --dir close-core/src --json three times and records wall-clock time.

## Capability check

The JSON parses, reports at least 50 files and includes a non-empty map string.

## Budget

Median wall-clock ceiling: 6000 ms in the ci profile; at least 3 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/user-text.
