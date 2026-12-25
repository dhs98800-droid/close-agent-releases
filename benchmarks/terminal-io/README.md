# Terminal I/O benchmark

## Measured path

Rendering the shared tool table to a terminal without colour (close tools --no-color).

## Workload

Runs close tools --no-color repeatedly and checks line count and markers.

## Capability check

Exit code 0 and the output contains read_file, run_shell and at least 20 lines.

## Budget

Median wall-clock ceiling: 2000 ms in the ci profile; at least 5 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/terminal-io.
