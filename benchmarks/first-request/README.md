# First request benchmark

## Measured path

Cold start of the close CLI binary: process launch, configuration defaults and version reporting.

## Workload

Runs close --version several times in the isolated benchmark home and records wall-clock time for each sample. No config file exists, so the binary exercises its built-in defaults.

## Capability check

Exit code 0 and stdout reports the workspace version from Cargo.toml. A version mismatch or a failed launch fails the case.

## Budget

Median wall-clock ceiling: 2500 ms in the ci profile; at least 5 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/first-request.
