# Tool-history browser benchmark

## Measured path

Full-text search across synthetic tool history through the real FTS5 engine.

## Workload

Seeds 120 messages mentioning run_shell and read_file (40 quick, 200 full) and runs close session search run_shell --json.

## Capability check

Search exits 0, parses as JSON and reports at least one content hit.

## Budget

Median wall-clock ceiling: 2500 ms in the ci profile; at least 3 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/tool-history-browser.
