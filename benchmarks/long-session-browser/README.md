# Long-session browser benchmark

## Measured path

Reading a long conversation as structured JSON (close export --format json).

## Workload

Seeds 400 synthetic messages (120 quick, 600 full) and exports JSON; the parsed message count is checked.

## Capability check

The export is valid JSON containing exactly the seeded message count.

## Budget

Median wall-clock ceiling: 4000 ms in the ci profile; at least 3 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/long-session-browser.
